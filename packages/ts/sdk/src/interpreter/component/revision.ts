/**
 * One installed compiled component revision, adapted to ordinary SDK Orb definitions.
 *
 * The checked contract plans services, hooks, contributions and incoming HTTP exactly as for
 * native hosts; a compiled component is described from its contract and its artifact's roles
 * (contributions, declared hooks, service lifetimes). Every guest entry is one callback admitted
 * by the revision gate and served by the component port, whose instrumented task observation
 * keeps admission and import attribution until physical completion. Kernel state, root resources,
 * declared hooks and the call's context are served by `kernel.ts`.
 */
import type { Declaration } from "../../authoring/declaration.ts";
import type { Contribution, OrbDefinition, ServiceDefinition } from "../../authoring/types.ts";
import type { Lifetime } from "../../bridge/identifiers.ts";
import { KernelOp } from "../../bridge/protocol.ts";
import {
  admitFactory,
  bindCaptured,
  declareFactory,
  disposeOrb,
  isolatedRevision,
  releaseEnvironment,
  signature,
  signatures,
  validateEnvironment,
  type CapturedDelivery,
  type CapturedArguments,
  type ResourceCapability,
  type ResourceReceiver,
  type AdaptedOrb,
  type AdaptedService,
} from "#tembra-adapters";
import { Context } from "../../runtime/context.ts";
import type { Environment } from "../../runtime/records.ts";
import { check, checkedResult, encode, VALUE_LIMIT, Encoded } from "../codec.ts";
import { Gate } from "../gate.ts";
import { HTTP_HANDLER, IngressExchange } from "../http-ingress.ts";
import { declaredHooks } from "../revision.ts";
import {
  query,
  type CheckedImplementation,
  type ContractPort,
  type Description,
  type InstallationPlan,
  type ReferenceBinding,
} from "../types.ts";
import { lift, shapes, type Signature, type WitFunction, type WitTypes } from "../wit-shape.ts";
import {
  ResourceOwner,
  resourceRoles,
  resourceDataFunction,
  resourceExport,
  type ResourceRoles,
} from "./resources.ts";
import { issueByteStream } from "./streams.ts";
import { viewMethod, importedResource } from "./host.ts";
import { ComponentKernel, isKernel, type LogObserver } from "./kernel.ts";
import type { StateBinding } from "./state.ts";
import type { ComponentPort } from "./port.ts";
import { ComponentScope, type BoundMethod, type CallbackScope, type ScopeOwner } from "./scope.ts";
import { converters, type FunctionValues, type GraphFunction, type TypeGraph } from "./values.ts";
import type { IngressBridge } from "./wasi-http.ts";

/** The contract's `describe` answer, as far as component execution reads it. */
export type Described = WitTypes &
  TypeGraph & {
    imports: {
      binding: string;
      contract?: string;
      type_only?: boolean;
      functions?: Record<string, WitFunction>;
    }[];
    exports: {
      binding: string;
      contract?: string;
      functions?: Record<string, WitFunction>;
    }[];
    /** Checked reference views; artifact metadata alone declares them. */
    references: Readonly<Record<string, ReferenceBinding>>;
    /** Verified state roles keyed by the owning service interface. */
    states?: Readonly<Record<string, StateBinding>>;
  };

/**
 * The roles a compiled artifact's metadata gives its exports, by interface identity: the hooks
 * it contributes to with their priority, the hooks it declares with their composition, and the
 * lifetime and linger of its services' objects.
 */
export interface CompiledRoles {
  readonly contributions: Readonly<Record<string, number>>;
  readonly states?: Readonly<Record<string, { binding: string; init: string; version: number }>>;
  readonly hooks?: Readonly<Record<string, "series" | "waterfall" | "bail">>;
  readonly services?: Readonly<Record<string, { lifetime: Lifetime; linger_ms: number }>>;
}

/**
 * A compiled component's description: one service per callable export interface, with the
 * lifetime and linger its policy names, and its declared hooks under their export's alias, as
 * the native executor describes it. Contribution callbacks and the kernel's own callbacks
 * (`tembra:guest`) are answered to their callers, never offered as services.
 */
export function compiledDescription(
  graph: Described,
  identity: { name: string; apiVersion: number },
  roles: CompiledRoles,
): Description {
  const services: Description["services"] = {};
  const hooks: NonNullable<Description["hooks"]> = {};
  const { contributions, hooks: declared = {}, services: policies = {} } = roles;
  const spelling = (name: string) => {
    const value = graph.javascriptNames[name];
    if (value === undefined) throw new Error(`Missing WIT JavaScript name for ${name}`);
    return value;
  };
  for (const entry of graph.exports) {
    if (!entry.contract || !entry.functions || !Object.keys(entry.functions).length) continue;
    const name = entry.contract.slice(entry.contract.indexOf("/") + 1).split("@")[0]!;
    if (Object.hasOwn(declared, entry.contract)) {
      hooks[spelling(name)] = declared[entry.contract]!;
      continue;
    }
    if (
      Object.hasOwn(contributions, entry.contract) ||
      isKernel(entry.contract) ||
      Object.values(graph.states ?? {}).some((state) => state.init === entry.binding)
    )
      continue;
    const policy = Object.hasOwn(policies, entry.contract) ? policies[entry.contract] : undefined;
    services[spelling(name)] = {
      methods: Object.keys(entry.functions).map(spelling),
      ...(policy ? { lifetime: policy.lifetime, linger: policy.linger_ms } : {}),
    };
  }
  return {
    name: identity.name,
    apiVersion: identity.apiVersion,
    services,
    hooks,
    contributes: { ...contributions },
  };
}

/** The admitted call's execution context for one guest entry. */
function entered(context: Context): Context {
  return new Context(
    context.session,
    context.root,
    context.invocation,
    context.session.kernel.command(KernelOp.EnterExecution, {
      call: context.invocation!.id,
      context: context.frame || undefined,
    }),
  );
}

export class ComponentRevision implements ScopeOwner {
  readonly gate = new Gate();
  readonly imports = new Map<string, string>();
  readonly importSignatures = new Map<string, string>();
  readonly importMethods = new Map<string, Map<string, BoundMethod>>();
  readonly views = new Map<string, Map<string, BoundMethod>>();
  readonly signatures = new Map<number, Signature>();
  readonly scopes = new Map<number, ComponentScope>();
  readonly importedResources = new Set<ResourceCapability>();
  readonly #issuedResources = new Map<number, Set<() => void>>();
  /** The instance's incoming-HTTP bridge from the HTTP adapter (`wasi.ts`). */
  ingressBridge: IngressBridge | undefined;
  /** The kernel's interfaces (`tembra:guest`) and the hooks this Orb declares. */
  readonly kernel: ComponentKernel;
  #closed = false;

  constructor(
    readonly port: ComponentPort,
    readonly contract: ContractPort,
    readonly graph: Described,
    readonly timeout: number,
    /** The Orb's name and where its `tembra:guest/context` log records go. */
    log: { readonly orb: string; readonly observer?: LogObserver } = { orb: "" },
  ) {
    this.kernel = new ComponentKernel(this, log.orb, log.observer);
    port.wasi.retired.addEventListener(
      "abort",
      () => {
        for (const owner of this.importedResources) owner.close();
        for (const owners of this.#issuedResources.values()) for (const retire of owners) retire();
      },
      { once: true },
    );
  }

  /** Call one typed export under an admitted callback and answer checked result bytes. */
  private async invoke(
    key: string,
    spelling: string,
    values: FunctionValues,
    slot: number,
    shape: Signature,
    environment: ComponentScope,
    scope: CallbackScope,
    input: Encoded,
    roles: ResourceRoles = {},
    receiver?: ResourceReceiver,
    retain?: (physical: Promise<void>) => void,
    arguments_?: CapturedArguments,
  ): Promise<Encoded | CapturedDelivery> {
    const unlock = await this.gate.enter(undefined, scope.signal);
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      unlock();
    };
    let continued = false;
    const issued: ResourceOwner[] = [];
    try {
      if (!!roles.receiver !== !!receiver)
        throw new Error("Resource receiver differs from signature");
      const borrowed = roles.receiver && receiver?.redeem(this, environment.id, roles.receiver);
      const checkedInput = check(this.contract, slot, true, input);
      let args = lift(shape.params, JSON.parse(checkedInput.text)) as unknown[];
      const consumed = new Set<number>();
      const uniqueOwners = new Set<ResourceCapability>();
      const owners = arguments_?.owners ?? [];
      const deliveries: {
        owner: ResourceCapability;
        nominal: import("./resources.ts").Nominal;
        wrap?: (owner: ResourceCapability) => object;
      }[] = [];
      if (roles.arguments) {
        if (!arguments_) throw new Error("Owned arguments require a private transfer");
        if (arguments_.accepted) throw new Error("Ownership transfer was already accepted");
        args = roles.arguments(args, (nominal, index) => {
          if (
            typeof index !== "number" ||
            !Number.isInteger(index) ||
            index < 0 ||
            consumed.has(index)
          )
            throw new Error("An owned argument must redeem each attachment exactly once");
          const owner = owners[index];
          if (
            !owner ||
            owner.nominal.interface !== nominal.interface ||
            owner.nominal.name !== nominal.name
          )
            throw new Error("Resource argument has another nominal type");
          if (uniqueOwners.has(owner)) throw new Error("Duplicate owned argument attachment");
          uniqueOwners.add(owner);
          const own = owner.issuedBy(this);
          const wrap = own ? undefined : importedResource(this.port, nominal).wrap;
          consumed.add(index);
          deliveries.push({ owner, nominal, ...(wrap ? { wrap } : {}) });
          return deliveries.length - 1;
        }) as unknown[];
      }
      if (consumed.size !== owners.length) throw new Error("Unused argument capability attachment");
      const guestArgs = values.guestArguments(args);
      const call = () => {
        const exports = this.port.exports?.[key];
        if (!exports) throw new Error(`The component does not export ${key}`);
        return resourceExport(
          exports,
          spelling,
          roles,
          borrowed || undefined,
          guestArgs,
          arguments_
            ? () => {
                arguments_.accept();
                return roles.arguments
                  ? (roles.arguments(guestArgs, (_nominal, index) => {
                      const delivery = deliveries[index as number]!;
                      if (!delivery.wrap) return delivery.owner.take(this, delivery.nominal);
                      this.importedResources.add(delivery.owner);
                      delivery.owner.whenClosed(() =>
                        this.importedResources.delete(delivery.owner),
                      );
                      return delivery.wrap(delivery.owner);
                    }) as unknown[])
                  : guestArgs;
              }
            : undefined,
        );
      };
      if (roles.stream) {
        const task = this.port.start(BigInt(environment.id), scope, call);
        retain?.(task.physical);
        const finished = task.finished.finally(() => {
          scope.cancel();
          release();
        });
        continued = true;
        let owner: import("./streams.ts").ByteStreamOwner | undefined;
        try {
          const raw = await task.result;
          owner = issueByteStream(raw, finished, scope.signal ?? new AbortController().signal);
          const value = check(this.contract, slot, false, encode(0));
          // Publication releases only the exclusive entry turn. Its task, imports, scope,
          // deadline and active-group fuel remain owned until physical completion.
          task.park();
          release();
          return { value, capabilities: [owner], finished };
        } catch (error) {
          owner?.close();
          await finished.catch(() => undefined);
          throw error;
        }
      }
      const result = await this.port.run(
        BigInt(environment.id),
        scope,
        async () => {
          const result = await values.fromGuest(call).catch((error: unknown) => {
            if (arguments_?.accepted) this.port.poison(error);
            throw error;
          });
          if (!roles.result) return result;
          return roles.result(result, (nominal, raw) => {
            if (typeof raw !== "object" || raw === null)
              throw new Error("Owned result is not a resource");
            const owner = new ResourceOwner(nominal, this, environment.id, raw, () => {
              return this.port.cleanup(async () => {
                const unlock = await this.gate.enter();
                try {
                  if (this.scopes.has(environment.id))
                    await this.port.destroy(() => {
                      const dispose = (raw as Disposable)[Symbol.dispose];
                      if (typeof dispose !== "function")
                        throw new Error("Resource has no destructor");
                      dispose.call(raw);
                    });
                } finally {
                  unlock();
                }
              });
            });
            let owners = this.#issuedResources.get(environment.id);
            if (!owners) this.#issuedResources.set(environment.id, (owners = new Set()));
            const retire = owner.retirement();
            owners.add(retire);
            owner.whenRetired(() => owners.delete(retire));
            issued.push(owner);
            return issued.length - 1;
          });
        },
        retain,
      );
      const value = check(this.contract, slot, false, encode(result, VALUE_LIMIT, shape.result));
      return roles.owned ? { value, capabilities: issued } : value;
    } catch (error) {
      for (const owner of issued) owner.close();
      throw error;
    } finally {
      if (!continued) {
        scope.cancel();
        release();
      }
    }
  }

  /**
   * The host-local incoming HTTP service of a `wasi:http/handler` export. It has no contract
   * signature, so no WIT dependency can bind it, and its method accepts only an exchange issued by
   * `Host.handleHttp`. One request is one admitted callback: the response head is published as
   * soon as the handler returns it, while the callback stays admitted until the task's real exit
   * and the end of the response delivery.
   */
  private ingress(
    contract: string,
    description: Description,
    create: (service: string) => (declaration: Declaration) => Promise<ComponentScope>,
    admit: () => Promise<() => void>,
  ): ServiceDefinition {
    if (contract !== HTTP_HANDLER) throw new Error(`Unsupported incoming HTTP export ${contract}`);
    const service = this.graph.javascriptNames["handler"];
    const method = this.graph.javascriptNames["handle"];
    if (!service || !method) throw new Error("Missing prepared incoming HTTP handler names");
    const declared = description.services[service];
    if (!declared?.methods.includes(method))
      throw new Error(`The Orb exports ${HTTP_HANDLER} without a ${service}.${method} handler`);
    return {
      [declareFactory]: create(service),
      lifetime: declared.lifetime,
      linger: declared.linger,
      [admitFactory]: admit,
      methods: {
        handle: async (
          environment: ComponentScope,
          context: Context,
          value: unknown,
        ): Promise<void> => {
          const exchange = IngressExchange.claim(value);
          const bridge = this.ingressBridge;
          if (!bridge) throw new Error("This browser host has no incoming HTTP bridge");
          const scope = environment.exchange(entered(context));
          let failure: unknown = new Error("the HTTP handler callback ended");
          let physical: Promise<void> | undefined;
          const release = await this.gate.enter(undefined, scope.signal);
          try {
            const task = this.port.start(BigInt(environment.id), scope, async () => {
              const handle = this.port.exports?.[HTTP_HANDLER]?.[method];
              if (typeof handle !== "function")
                throw new Error(`The component does not export ${HTTP_HANDLER}#${method}`);
              try {
                return { ok: await handle(bridge.request(exchange.own())) };
              } catch (error) {
                // The handler's typed `err` lane refuses the request; anything else is a trap.
                if (error === null || typeof error !== "object" || !Object.hasOwn(error, "payload"))
                  throw error;
                return { err: (error as { payload: unknown }).payload };
              }
            });
            physical = task.physical;
            const { result, finished } = task;
            let delivery: Promise<void> | undefined;
            try {
              const outcome = await result;
              if ("ok" in outcome) delivery = bridge.respond(outcome.ok, exchange);
              else exchange.refuse(outcome.err as never);
            } finally {
              await finished;
            }
            await delivery;
            failure = undefined;
          } catch (error) {
            failure = error;
            throw error;
          } finally {
            exchange.settle(failure);
            scope.cancel();
            await physical?.catch(() => undefined);
            release();
          }
        },
      },
    } as AdaptedService;
  }

  /** Build callback definitions from the checked plan. */
  definition(
    identity: Pick<OrbDefinition, "name" | "apiVersion">,
    installation: InstallationPlan,
    description: Description,
  ): OrbDefinition {
    const checked = query<CheckedImplementation>(this.contract, {
      kind: "implementation",
      name: identity.name,
      apiVersion: identity.apiVersion,
      value: description,
      bindings: installation.bindings,
    });
    const { plan } = checked;
    const graph = this.graph;
    const compile = shapes(graph);
    const convert = converters(graph);
    const names = graph.javascriptNames;
    const exported = (contract: string, method: string): WitFunction => {
      const entry = graph.exports.find((item) => item.contract === contract);
      const found = Object.entries(entry?.functions ?? {}).find(([name]) => names[name] === method);
      if (!found) throw new Error(`Missing prepared signature for ${contract}#${method}`);
      return found[1];
    };
    // A declared hook runs its plan through the kernel, its values checked by its callback.
    this.kernel.declareHooks(checked.hooks.hooks, (hook) =>
      compile(exported(hook.name, hook.method)),
    );
    for (const [binding, service] of Object.entries(installation.importServices)) {
      if (checked.hooks.contributions.some((contribution) => contribution.binding === binding))
        continue;
      this.imports.set(binding, service);
      const provider = installation.bindings[binding];
      const requirement =
        provider?.kind === "orb"
          ? plan.orb.requires.find((item) => item.orb === provider.name)
          : undefined;
      const signature_ =
        requirement && Object.hasOwn(requirement.signatures, service)
          ? requirement.signatures[service]
          : undefined;
      if (signature_) this.importSignatures.set(binding, signature_);
      const selected = graph.imports.find((item) => item.binding === binding);
      if (!selected?.functions) throw new Error("Missing prepared import signatures");
      const view = graph.references[binding];
      if (view) {
        // Only checked methods are callable; the acquisition result is never data.
        const methods = new Map<string, BoundMethod>();
        for (const [name, provider] of Object.entries(view.methods)) {
          const fn = selected.functions[name];
          if (!fn) throw new Error(`Missing prepared signature for ${binding}#${name}`);
          const slot = this.contract.bind(binding, name, false);
          this.signatures.set(slot, compile(viewMethod(fn)));
          methods.set(name, { name: provider, slot });
        }
        this.views.set(binding, methods);
        continue;
      }
      const methods = new Map<string, BoundMethod>();
      for (const [name, fn] of Object.entries(selected.functions)) {
        const spelling = names[name];
        if (!spelling || methods.has(spelling)) throw new Error("Ambiguous prepared import method");
        const slot = this.contract.bind(binding, name, false);
        const roles = resourceRoles(graph, selected.contract ?? binding, {
          ...fn,
          name,
        } as GraphFunction);
        this.signatures.set(slot, compile(resourceDataFunction(fn as GraphFunction, roles)));
        methods.set(spelling, { name, slot, roles });
      }
      this.importMethods.set(binding, methods);
    }
    let rootScope: ComponentScope | undefined;
    // A compiled component has no factory code: a factory issues the host scope and declares
    // what the component's kernel callbacks describe for it. The factory's admission holds the
    // gate, so those callbacks enter the component directly.
    const create =
      (service: string | null, contract?: string) => async (declaration: Declaration) => {
        const scope = new ComponentScope(this, declaration, service);
        if (service === null) rootScope = scope;
        this.scopes.set(scope.id, scope);
        await this.kernel.declare(scope, declaration, service, contract);
        return scope;
      };
    const admit = () => this.gate.enter(Math.max(1, Math.floor(this.timeout / 2)));
    const services: Record<string, ServiceDefinition> = {};
    for (const service of checked.services) {
      const { interface: binding, alias } = service;
      const functions = graph.exports.find((item) => item.binding === binding)?.functions;
      services[service.name] = {
        [signature]: service.signature,
        [declareFactory]: create(alias, binding),
        lifetime: service.lifetime,
        linger: service.linger,
        [admitFactory]: admit,
        methods: Object.fromEntries(
          Object.entries(service.methods).map(([method, spelling]) => {
            const slot = this.contract.bind(binding, method, true);
            const fn = functions?.[method];
            if (!fn) throw new Error(`Missing prepared signature for ${binding}#${method}`);
            const roles = resourceRoles(graph, binding, {
              ...fn,
              name: method,
            } as GraphFunction);
            const data = resourceDataFunction(fn as GraphFunction, roles);
            const shape = compile(data);
            const values = convert(data);
            this.signatures.set(slot, shape);
            const invoke = (
              environment: ComponentScope,
              context: Context,
              input: Encoded,
              receiver?: ResourceReceiver,
              retain?: (physical: Promise<void>) => void,
              arguments_?: CapturedArguments,
            ) =>
              this.invoke(
                binding,
                spelling,
                values,
                slot,
                shape,
                environment,
                environment.exchange(entered(context)),
                input,
                roles,
                receiver,
                retain,
                arguments_,
              );
            const invokeData = async (
              environment: ComponentScope,
              context: Context,
              args: readonly unknown[],
              retain?: (physical: Promise<void>) => void,
            ) => {
              const input = check(
                this.contract,
                slot,
                true,
                encode(args, VALUE_LIMIT, shape.params),
              );
              const output = await invoke(environment, context, input, undefined, retain);
              if (!(output instanceof Encoded)) {
                for (const capability of output.capabilities ?? []) capability.close();
                await output.finished;
                throw new Error("A data-only caller cannot receive a host capability");
              }
              return lift(shape.result, JSON.parse(output.text));
            };
            return [
              method,
              bindCaptured(
                (environment: ComponentScope, context: Context, ...args: unknown[]) =>
                  invokeData(environment, context, args),
                service.signature,
                invoke,
                invokeData,
              ),
            ];
          }),
        ),
      } as AdaptedService;
    }
    // Service names are kernel-global, `<orb>::<interface>` like the contract's own services.
    if (plan.ingress)
      services[`${identity.name}::${HTTP_HANDLER}`] = this.ingress(
        plan.ingress,
        description,
        create,
        admit,
      );
    const contributes: Record<string, Record<string, Contribution>> = {};
    for (const binding of checked.hooks.contributions) {
      const fn = exported(binding.name, binding.method);
      const shape = compile(fn);
      const values = convert(fn as GraphFunction);
      this.signatures.set(binding.slot, shape);
      (contributes[binding.target] ??= {})[binding.name] = {
        priority: binding.priority,
        handle: async (context, input) => {
          if (!rootScope || this.scopes.get(rootScope.id) !== rootScope)
            throw new Error("Contribution Orb scope is unavailable");
          const arguments_ = check(
            this.contract,
            binding.slot,
            true,
            encode([input], VALUE_LIMIT, shape.params),
          );
          let physical: Promise<void> | undefined;
          let result: Encoded | CapturedDelivery;
          try {
            result = await this.invoke(
              binding.name,
              binding.method,
              values,
              binding.slot,
              shape,
              rootScope,
              rootScope.exchange(entered(context)),
              arguments_,
              {},
              undefined,
              (actual) => {
                physical = actual;
              },
            );
          } finally {
            // Contributions have no early capability lane: retain their owned operation
            // until actual guest/provider exit, including after a bounded failure.
            await physical?.catch(() => undefined);
          }
          if (!(result instanceof Encoded)) {
            for (const capability of result.capabilities ?? []) capability.close();
            throw new Error("A contribution cannot carry a host capability");
          }
          const value = lift(
            shape.result,
            JSON.parse(checkedResult(this.contract, binding.slot, result.text).text),
          );
          return binding.optional && value === null ? undefined : value;
        },
      };
    }
    return {
      name: identity.name,
      apiVersion: identity.apiVersion,
      services,
      hooks: declaredHooks(checked.hooks.hooks),
      contributes,
      requires: Object.fromEntries(
        plan.orb.requires.map((requirement) => [
          requirement.orb,
          { ...requirement, [signatures]: requirement.signatures },
        ]),
      ),
      [isolatedRevision]: true,
      [declareFactory]: create(null),
      // A reload adopts a retained state only once the component validated it.
      [validateEnvironment]: async (environment: Environment, value: unknown) => {
        const scope = this.scopes.get(environment.id);
        if (!scope) throw new Error("Validator scope is gone");
        const release = await this.gate.enter();
        try {
          await this.kernel.validate(scope, value);
        } finally {
          release();
        }
      },
      [admitFactory]: admit,
      [releaseEnvironment]: async (environment: Environment) => {
        if (environment === environment.orb.scope) {
          for (const owner of this.importedResources) owner.close();
          this.importedResources.clear();
        }
        // Environment release owns any remaining exported instances. Drain while the
        // environment is still registered, so each guest destructor runs exactly once.
        const owners = this.#issuedResources.get(environment.id);
        for (const retire of owners ?? []) retire();
        // Closing schedules drops through the port's physical cleanup queue.
        await this.port.settled();
        this.#issuedResources.delete(environment.id);
        this.kernel.release(environment.id);
        this.scopes.delete(environment.id);
      },
      [disposeOrb]: async () => {
        if (this.#closed) return;
        if (this.scopes.size) throw new Error("Component still owns physical scopes");
        await this.port.close();
        this.#closed = true;
      },
    } as AdaptedOrb;
  }
}
