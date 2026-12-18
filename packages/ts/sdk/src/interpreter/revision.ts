import type { Description, ReferenceBinding } from "./types.ts";
import type { Declaration } from "../authoring/declaration.ts";
import type {
  OrbDefinition,
  ServiceDefinition,
  HookDefinition,
  Contribution,
} from "../authoring/types.ts";
import { series, waterfall, bail } from "../authoring/hooks.ts";
import { KernelOp } from "../bridge/protocol.ts";
import {
  declareFactory,
  bindCaptured,
  signature,
  signatures,
  validateEnvironment,
  admitFactory,
  disposeOrb,
  isolatedRevision,
  releaseEnvironment,
  type AdaptedOrb,
  type AdaptedService,
} from "#tembra-adapters";
import { deriveContext, type Context } from "../runtime/context.ts";
import type { Environment } from "../runtime/records.ts";

import { check, encode, packet, checkedResult, VALUE_LIMIT, type Encoded } from "./codec.ts";
import { HTTP_HANDLER, IngressExchange } from "./http-ingress.ts";
import { Gate } from "./gate.ts";
import { Scope } from "./scope.ts";
import { ComponentState, type StateBinding } from "./component/state.ts";
import {
  query,
  type ContractPort,
  type ExportedInterface,
  type HookBinding,
  type CheckedImplementation,
  type InstallationPlan,
  type InterpreterPort,
  type ExecutionScope,
} from "./types.ts";
import { lift, shapes, type Signature, type WitFunction, type WitTypes } from "./wit-shape.ts";

/** The contract's `describe` answer, as far as this adapter reads it. */
type Described = WitTypes & {
  references: Readonly<Record<string, ReferenceBinding>>;
  states?: Readonly<Record<string, StateBinding>>;
  imports: { binding: string; functions?: Record<string, WitFunction> }[];
  exports: { binding: string; contract?: string; functions?: Record<string, WitFunction> }[];
};

/**
 * Build the interpreter Load's exported-function table from the prepared contract, exactly as the
 * native host does (`adapter::exported_functions`): every function of an exported interface with
 * an identity, under the export slot `bind` returns for it. The incoming HTTP handler is served
 * only through `ingress`, so it has no id.
 */
export function exportedFunctions(
  description: {
    readonly javascriptNames: Readonly<Record<string, string>>;
    readonly exports: readonly {
      readonly contract?: string | null;
      readonly functions?: Readonly<Record<string, unknown>>;
    }[];
  },
  contract: Pick<ContractPort, "bind">,
): ExportedInterface[] {
  const names = description.javascriptNames;
  const spelling = (name: string) => {
    const spelled = names[name];
    if (spelled === undefined) throw new Error(`Missing WIT JavaScript name for ${name}`);
    return spelled;
  };
  return description.exports.flatMap((item) => {
    const identity = item.contract;
    const functions = Object.keys(item.functions ?? {});
    if (!identity || !functions.length || identity === HTTP_HANDLER) return [];
    return [
      {
        interface: identity,
        service: spelling(identity.split("/").at(-1)!.split("@")[0]!),
        functions: functions.map(
          (name) => [contract.bind(identity, name, true), spelling(name)] as const,
        ),
      },
    ];
  });
}

/**
 * One definition per hook a checked implementation declares, composed as it declares: shared by
 * source revisions and prepared components, so a hook composes alike whatever declared it.
 */
export function declaredHooks(bindings: readonly HookBinding[]): Record<string, HookDefinition> {
  const hooks: Record<string, HookDefinition> = {};
  for (const binding of bindings) {
    const hook =
      binding.composition === "series"
        ? series()
        : binding.composition === "bail"
          ? bail()
          : waterfall();
    hooks[binding.name] = Object.assign(hook, { [signature]: binding.signature });
  }
  return hooks;
}

/** One isolated revision translates callbacks into ordinary SDK declarations and calls. */
export class Revision {
  readonly gate = new Gate();
  readonly deniedImports = new Set<string>();
  readonly imports = new Map<string, string>();
  /** Checked reference views use the Orb table, shared by the compiled Store. */
  readonly views = new Map<string, ReferenceBinding>();
  readonly importSignatures = new Map<string, string>();
  readonly importMethods = new Map<string, Map<string, { name: string; slot: number }>>();
  readonly hooks = new Map<string, HookBinding>();
  /** Where WIT `u64`/`s64` occur in each bound slot's arguments and result. */
  readonly signatures = new Map<number, Signature>();
  readonly scopes = new Map<number, Scope>();
  /** Verified component state roles, also used when the physical worker is native. */
  readonly states = new Map<string, ComponentState>();
  active = false;
  #closed = false;

  /** Both transports share the resolved Rust contract; the SDK remains the sole lifecycle adapter. */
  constructor(
    readonly port: InterpreterPort,
    readonly contract: ContractPort,
    readonly timeout: number,
  ) {}

  /** Run pure synchronous guest work only while its enclosing factory owns admission. */
  private async declare(command: string, scope: ExecutionScope): Promise<unknown> {
    this.active = true;
    try {
      scope.start?.(this.timeout);
      return await this.port.declare(command, scope);
    } finally {
      scope.cancel();
      this.active = false;
    }
  }

  /**
   * Run same-revision resource callbacks and decode their reply after physical settlement.
   * Cross-revision methods use executeText and check the original bytes before decoding.
   */
  async execute(command: string, scope: ExecutionScope): Promise<unknown> {
    return JSON.parse(await this.executeText(command, scope));
  }

  /** Retain the original reply until its prepared result signature has checked the bytes. */
  private async executeText(command: string, scope: ExecutionScope): Promise<string> {
    const release = await this.gate.enter(scope);
    this.active = true;
    try {
      scope.start?.(this.timeout);
      scope.check();
      return await this.port.execute(command, scope);
    } finally {
      scope.cancel();
      this.active = false;
      release();
    }
  }

  /**
   * The host-local incoming HTTP service. It has no contract signature, so no WIT dependency can
   * bind it, and its method accepts only an exchange issued by `Host.handleHttp`. One request is
   * one callback of this revision: it holds the gate until the response delivery ended.
   */
  private ingress(
    contract: string,
    description: { javascriptNames: Record<string, string> },
    create: (service: string) => (declaration: Declaration) => Promise<Scope>,
  ): ServiceDefinition {
    if (contract !== HTTP_HANDLER) throw new Error(`Unsupported incoming HTTP export ${contract}`);
    const service = description.javascriptNames["handler"];
    const method = description.javascriptNames["handle"];
    if (!service || !method) throw new Error("Missing prepared incoming HTTP handler names");
    const declared = (JSON.parse(this.port.description()) as Description).services[service];
    if (!declared?.methods.includes(method))
      throw new Error(`The Orb exports ${HTTP_HANDLER} without a ${service}.${method} handler`);
    return {
      [declareFactory]: create(service),
      lifetime: declared.lifetime,
      linger: declared.linger,
      [admitFactory]: () => this.gate.enter(),
      methods: {
        handle: async (environment: Scope, context: Context, value: unknown): Promise<void> => {
          const exchange = IngressExchange.claim(value);
          if (!this.port.ingress)
            throw new Error("This host does not serve incoming HTTP for source Orbs yet");
          const entered = deriveContext(
            context,
            context.session.kernel.command(KernelOp.EnterExecution, {
              call: context.invocation!.id,
              context: context.frame || undefined,
            }),
          );
          const scope = environment.exchange({ context: entered });
          const release = await this.gate.enter(scope);
          this.active = true;
          try {
            scope.start?.(this.timeout);
            scope.check();
            await this.port.ingress(
              { environment: environment.id, service, method },
              exchange,
              scope,
            );
          } finally {
            scope.cancel();
            this.active = false;
            release();
          }
        },
      },
    } as AdaptedService;
  }

  /** Build callback definitions from WIT rather than asking consumers to repeat service metadata. */
  definition(
    identity: Pick<OrbDefinition, "name" | "apiVersion">,
    installation: InstallationPlan,
  ): OrbDefinition {
    const { importServices: imports } = installation;
    for (const [binding, provider] of Object.entries(installation.bindings))
      if (provider.kind === "denied" && !binding.startsWith("wasi:"))
        this.deniedImports.add(binding);
    const checked = query<CheckedImplementation>(this.contract, {
      kind: "implementation",
      name: identity.name,
      apiVersion: identity.apiVersion,
      value: JSON.parse(this.port.description()) as Description,
      bindings: installation.bindings,
    });
    const { plan } = checked;
    const description = query<Described>(this.contract, { kind: "describe" });
    const compile = shapes(description);
    const names = description.javascriptNames;
    for (const [service, binding] of Object.entries(description.states ?? {})) {
      this.states.set(
        service,
        new ComponentState(service, binding, this.contract, this.signatures),
      );
      for (const [exports, identity, methods] of [
        [true, binding.init, ["initial", "validate"]],
        [false, binding.binding, ["current", "read", "apply"]],
      ] as const) {
        const entry = (exports ? description.exports : description.imports).find(
          (entry) => entry.binding === identity,
        );
        for (const name of methods) {
          const fn = entry?.functions?.[name];
          if (!fn) throw new Error(`Missing checked state function ${identity}#${name}`);
          this.signatures.set(binding[name], compile(fn));
        }
      }
    }
    /**
     * The callback of the exported hook interface `contract`. Hook and contribution bindings carry
     * that full interface identity (the contract's own resolver chose it), so it is looked up as is.
     */
    const callback = (contract: string, method: string): WitFunction => {
      const exported = description.exports.find((item) => item.contract === contract);
      const found = Object.entries(exported?.functions ?? {}).find(
        ([name]) => names[name] === method,
      );
      if (!found) throw new Error(`Missing prepared signature for ${contract}#${method}`);
      return found[1];
    };
    for (const hook of checked.hooks.hooks) {
      this.hooks.set(hook.alias, hook);
      this.signatures.set(hook.slot, compile(callback(hook.name, hook.method)));
    }
    for (const [binding, service] of Object.entries(imports)) {
      if (checked.hooks.contributions.some((contribution) => contribution.binding === binding))
        continue;
      this.imports.set(binding, service);
      const provider = installation.bindings[binding];
      const requirement =
        provider?.kind === "orb"
          ? plan.orb.requires.find((item) => item.orb === provider.name)
          : undefined;
      const signature =
        requirement && Object.hasOwn(requirement.signatures, service)
          ? requirement.signatures[service]
          : undefined;
      if (signature) this.importSignatures.set(binding, signature);
      const selected = description.imports.find((item) => item.binding === binding);
      if (!selected?.functions) throw new Error("Missing prepared import signatures");
      const view = description.references[binding];
      if (view) this.views.set(binding, view);
      const methods = new Map<string, { name: string; slot: number }>();
      for (const [name, fn] of Object.entries(selected.functions)) {
        if (view?.acquire === name) continue;
        const spelling = description.javascriptNames[name];
        if (!spelling || methods.has(spelling)) throw new Error("Ambiguous prepared import method");
        const slot = this.contract.bind(binding, name, false);
        this.signatures.set(slot, compile(view ? { ...fn, params: fn.params.slice(1) } : fn));
        methods.set(spelling, { name: view?.methods[name] ?? name, slot });
      }
      this.importMethods.set(binding, methods);
    }
    const contextualFactories = description.imports.some(
      (entry) => entry.binding === "tembra:guest/context@1.0.0",
    );
    let rootScope: Scope | undefined;
    const create =
      (service: string | null, contract?: string) => async (declaration: Declaration) => {
        const scope = new Scope(this, declaration, service, contract);
        if (service === null) rootScope = scope;
        this.scopes.set(scope.id, scope);
        const command = JSON.stringify({ kind: "create", environment: scope.id, service });
        if (service !== null && contextualFactories) {
          await declaration.session.calls.root(
            (context) => this.declare(command, scope.exchange({ declaration, context })),
            false,
            undefined,
            declaration.principal,
          );
        } else {
          await this.declare(command, scope.exchange({ declaration }));
        }
        return scope;
      };
    const services: Record<string, ServiceDefinition> = {};
    for (const service of checked.services) {
      const { interface: binding, alias } = service;
      const exported = description.exports.find((item) => item.binding === binding)?.functions;
      services[service.name] = {
        [signature]: service.signature,
        [declareFactory]: create(alias, binding),
        lifetime: service.lifetime,
        linger: service.linger,
        [admitFactory]: () => this.gate.enter(),
        methods: Object.fromEntries(
          Object.keys(service.methods).map((method) => {
            // The guest selects the method by this export slot through its Load table.
            const slot = this.contract.bind(binding, method, true);
            const fn = exported?.[method];
            if (!fn) throw new Error(`Missing prepared signature for ${binding}#${method}`);
            const shape = compile(fn);
            this.signatures.set(slot, shape);
            const invoke = async (
              environment: Scope,
              context: Context,
              input: Encoded,
            ): Promise<Encoded> => {
              const entered = deriveContext(
                context,
                context.session.kernel.command(KernelOp.EnterExecution, {
                  call: context.invocation!.id,
                  context: context.frame || undefined,
                }),
              );
              const text = await this.executeText(
                packet(
                  { kind: "invoke", environment: environment.id, function: slot },
                  "args",
                  input,
                ),
                environment.exchange({ context: entered }),
              );
              return checkedResult(this.contract, slot, text);
            };
            return [
              method,
              bindCaptured(
                async (environment: Scope, context: Context, ...args: unknown[]) => {
                  // Host values are captured once, with WIT 64-bit positions typed in the walk.
                  const input = check(
                    this.contract,
                    slot,
                    true,
                    encode(args, VALUE_LIMIT, shape.params),
                  );
                  const text = (await invoke(environment, context, input)).text;
                  return lift(shape.result, JSON.parse(text));
                },
                service.signature,
                invoke,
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
      );
    const hooks = declaredHooks(checked.hooks.hooks);
    const contributes: Record<string, Record<string, Contribution>> = {};
    for (const binding of checked.hooks.contributions) {
      const shape = compile(callback(binding.name, binding.method));
      this.signatures.set(binding.slot, shape);
      (contributes[binding.target] ??= {})[binding.name] = {
        priority: binding.priority,
        handle: async (context, input) => {
          if (!rootScope || this.scopes.get(rootScope.id) !== rootScope)
            throw new Error("Contribution Orb scope is unavailable");
          const entered = deriveContext(
            context,
            context.session.kernel.command(KernelOp.EnterExecution, {
              call: context.invocation!.id,
              context: context.frame || undefined,
            }),
          );
          const arguments_ = check(
            this.contract,
            binding.slot,
            true,
            encode([input], VALUE_LIMIT, shape.params),
          );
          const result = await this.executeText(
            packet(
              { kind: "contribute", environment: rootScope.id, function: binding.slot },
              "args",
              arguments_,
            ),
            rootScope.exchange({ context: entered }),
          );
          const value = lift(
            shape.result,
            JSON.parse(checkedResult(this.contract, binding.slot, result).text),
          );
          return binding.optional && value === null ? undefined : value;
        },
      };
    }
    return {
      name: identity.name,
      apiVersion: identity.apiVersion,
      services,
      hooks,
      contributes,
      requires: Object.fromEntries(
        plan.orb.requires.map((requirement) => [
          requirement.orb,
          { ...requirement, [signatures]: requirement.signatures },
        ]),
      ),
      [isolatedRevision]: true,
      [declareFactory]: create(null),
      [validateEnvironment]: async (environment: Environment, value: unknown) => {
        const scope = this.scopes.get(environment.id);
        if (!scope) throw new Error("Validator scope is gone");
        const release = await this.gate.enter();
        try {
          const typed =
            scope.stateService === undefined ? undefined : this.states.get(scope.stateService);
          for (const callback of scope.validators)
            await this.declare(
              packet(
                { kind: "validate", callback },
                "value",
                encode(typed ? typed.wire(value) : value),
              ),
              scope.exchange({ validation: true }),
            );
        } finally {
          release();
        }
      },
      [admitFactory]: () => this.gate.enter(),
      [releaseEnvironment]: async (environment: Environment) => {
        const scope = this.scopes.get(environment.id);
        if (!scope) return;
        this.scopes.delete(scope.id);
        const release = await this.gate.enter();
        try {
          await this.port.release(scope.id);
        } finally {
          release();
        }
      },
      [disposeOrb]: async () => {
        if (this.#closed) return;
        if (this.scopes.size) throw new Error("Interpreter still owns physical scopes");
        await this.port.close();
        this.#closed = true;
      },
    } as AdaptedOrb;
  }
}
