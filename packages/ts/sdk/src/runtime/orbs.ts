import { skipParticipant } from "../authoring/hooks.ts";
import {
  captureEnvironment,
  admitFactory,
  disposeDefinitions,
  discardDefinitions,
  prepareDefinitions,
  isolate,
  isolatedRevision,
  signature,
  signatures,
  type AdaptedHostOptions,
  type AdaptedService,
  type AdaptedOrb,
} from "#tembra-adapters";
import { Declaration } from "../authoring/declaration.ts";
import { orb } from "../authoring/orb.ts";
import type {
  ContributionHandler,
  OrbDefinition,
  OrbInput,
  Participant,
} from "../authoring/types.ts";
import { Lifetime } from "../bridge/identifiers.ts";
import type { OrbDeclaration, Reload } from "../bridge/kernel.ts";
import { EnvironmentPhase, KernelOp, OwnerKind } from "../bridge/protocol.ts";
import { refuse, TembraError } from "../error.ts";
import { Errors } from "../errors.ts";
import { Context, context as checkedContext, issuedContext } from "./context.ts";
import type { Environment, OrbRecord } from "./records.ts";
import type { Session } from "./session.ts";

export class Orbs {
  readonly records = new Map<number, OrbRecord>();
  readonly operations = new Map<number, { orb: OrbRecord; handler: ContributionHandler }>();
  #ready = new Map<number, Promise<void>>();
  #ordinals = new Map<string, number>();

  /** Retain local implementations and contribution callbacks. */
  constructor(readonly session: Session) {}

  /** Capture definitions and encode their kernel-owned contracts. */
  declarations(definitions: readonly OrbDefinition[]): {
    definitions: OrbDefinition[];
    metadata: OrbDeclaration[];
  } {
    const captured = definitions.map((definition) => orb(definition));
    const current = this.session.kernel.command(KernelOp.Orbs);
    const lookup = (name: string) => captured.find((f) => f.name === name);
    const metadata = captured.map((definition) => {
      if (
        !this.session.kernel.features.views &&
        Object.values(definition.services ?? {}).some((service) => service.access)
      )
        throw new TembraError(Errors.Unsupported.Views);
      const requires = Object.entries(definition.requires ?? {}).map(([alias, requirement]) => {
        const name = requirement.orb ?? alias;
        const provider = lookup(name);
        const info = current.find((f) => f.name === name);
        const names = provider
          ? Object.keys(provider.services ?? {})
          : (info?.services.map((s) => s.name) ?? []);
        const service = names.includes(alias) ? alias : names.length === 1 ? names[0] : undefined;
        if (requirement.methods && !service)
          refuse(Errors.Invalid.DependencyService, `Use explicit services for ${name}`);
        return {
          orb: name,
          apiVersion: requirement.apiVersion,
          services:
            requirement.services ??
            (requirement.methods ? { [service!]: requirement.methods } : {}),
          signatures:
            (requirement as typeof requirement & { [signatures]?: Record<string, string> })[
              signatures
            ] ?? {},
          hooks: requirement.hooks ?? [],
          hookSignatures: requirement.hookSignatures ?? {},
        };
      });
      for (const [alias, hooks] of Object.entries(definition.contributes ?? {})) {
        const requirement = definition.requires?.[alias];
        if (!requirement) refuse(Errors.Invalid.HookDependency, alias);
        for (const [hook, contribution] of Object.entries(hooks)) {
          if (!requirement.hooks?.includes(hook)) refuse(Errors.Invalid.HookDependency, hook);
          const priority = typeof contribution === "function" ? 0 : (contribution.priority ?? 0);
          if (!Number.isInteger(priority) || priority < -0x8000_0000 || priority > 0x7fff_ffff)
            refuse(Errors.Invalid.Priority);
        }
      }
      return {
        name: definition.name,
        apiVersion: definition.apiVersion,
        requires,
        hooks: Object.keys(definition.hooks ?? {}),
        hookSignatures: Object.fromEntries(
          Object.entries(definition.hooks ?? {}).flatMap(([name, hook]) => {
            const prepared = (hook as import("./adapters.ts").AdaptedHook)[signature];
            return prepared ? [[name, prepared]] : [];
          }),
        ),
        isolated: (definition as AdaptedOrb)[isolatedRevision] === true,
        services: Object.entries(definition.services ?? {}).map(([name, service]) => ({
          name,
          methods: Object.keys(service.methods),
          signature: (service as AdaptedService)[signature],
          lifetime: service.lifetime ?? Lifetime.Referenced,
          linger: service.linger ?? 0,
        })),
      };
    });
    return { definitions: captured, metadata };
  }

  /** Commit new orb metadata before opening its scopes. */
  async install(definitions: readonly OrbInput[]): Promise<void> {
    const candidates = prepareDefinitions(
      definitions,
      (this.session.options as AdaptedHostOptions)[isolate],
    );
    const materialized = Array.isArray(candidates) ? candidates : await candidates;
    let prepared: ReturnType<Orbs["declarations"]>;
    let reload: Reload;
    try {
      if (this.session.closing) throw new TembraError(Errors.Closed.Host);
      const current = this.session.kernel.command(KernelOp.Orbs);
      if (materialized.some((candidate) => current.some((orb) => orb.name === candidate.name)))
        refuse(Errors.Invalid.OrbInstalled, "Use reload to replace an installed orb");
      prepared = this.declarations(materialized);
      reload = this.session.kernel.command(KernelOp.Prepare, { orbs: prepared.metadata });
      this.session.kernel.command(KernelOp.Commit, { ticket: reload.id });
    } catch (error) {
      return discardDefinitions(materialized, error);
    }
    const records = reload.orbs.map((info) => ({
      info,
      definition: prepared.definitions.find((f) => f.name === info.name)!,
    }));
    for (const record of records) this.records.set(record.info.id, record);
    for (const record of records) this.registerContributions(record);
    await Promise.all(records.map((record) => this.ready(record)));
    for (const record of records) {
      for (const service of record.info.services.filter((s) => s.lifetime === Lifetime.Host)) {
        const reference = await this.session.handles.get(service.name, "main", {
          principal: "host",
        });
        reference.release();
      }
    }
    this.session.lifecycle.flush();
  }

  /** Declare one shared scope for this orb version. */
  scope(record: OrbRecord): Environment | Promise<Environment> {
    if (record.scope) return record.scope;
    const environment = this.session.scopes.environment(
      { kind: OwnerKind.Orb, id: record.info.owner },
      record,
    );
    record.scope = environment;
    return captureEnvironment(record.definition, new Declaration(this.session, environment));
  }

  /** Share pending activation and clean up failed orb scopes. */
  ready(record: OrbRecord): Promise<void> {
    if (record.scope?.phase === EnvironmentPhase.Live) return Promise.resolve();
    let ready = this.#ready.get(record.info.id);
    if (!ready) {
      ready = (async () => {
        try {
          await this.session.scopes.readyHostScope();
          if (record.scope?.phase === EnvironmentPhase.Closed) delete record.scope;
          const release = await (record.definition as AdaptedOrb)[admitFactory]?.();
          let scope: Environment;
          try {
            const prepared = this.scope(record);
            scope = prepared instanceof Promise ? await prepared : prepared;
          } finally {
            release?.();
          }
          await this.session.programs.activate(scope.id);
        } catch (error) {
          if (record.scope) {
            await this.session.programs.cleanup([record.scope]);
            delete record.scope;
          }
          throw error;
        }
      })();
      this.#ready.set(record.info.id, ready);
      const clear = () => {
        if (this.#ready.get(record.info.id) === ready) this.#ready.delete(record.info.id);
      };
      ready.then(clear, clear);
    }
    return ready;
  }

  /** Register callback identities with stable contribution order. */
  registerContributions(record: OrbRecord): void {
    for (const [alias, hooks] of Object.entries(record.definition.contributes ?? {})) {
      const requirement = record.definition.requires![alias]!;
      const target = requirement.orb ?? alias;
      for (const [hook, contribution] of Object.entries(hooks)) {
        const operation = this.session.kernel.command(KernelOp.Allocate);
        const key = JSON.stringify([record.info.name, target, hook]);
        if (!this.#ordinals.has(key))
          this.#ordinals.set(key, this.session.kernel.command(KernelOp.ContributionOrdinal));
        this.operations.set(operation, {
          orb: record,
          handler: typeof contribution === "function" ? contribution : contribution.handle,
        });
        this.session.kernel.command(KernelOp.Contribute, {
          orb: record.info.id,
          target,
          hook,
          operation,
          priority: typeof contribution === "function" ? 0 : (contribution.priority ?? 0),
          ordinal: this.#ordinals.get(key)!,
        });
      }
    }
  }

  /** Validate the caller and execute the kernel's admitted hook plan. */
  async runHook(
    environment: Environment,
    name: string,
    context: Context,
    input: unknown,
  ): Promise<unknown> {
    context = checkedContext(context, this.session);
    const definition = environment.orb.definition.hooks?.[name];
    if (!definition) refuse(Errors.Invalid.Hook, name);
    const plan = this.session.kernel.command(KernelOp.HookPlan, {
      root: context.root,
      target: environment.orb.info.name,
      hook: name,
    });
    const participants = this.participants(plan);
    return definition.run(context, input, participants);
  }

  /** Await the kernel's single owner-bound hook observation, including after cancellation.
   * The observation starts with an empty metadata frame. It does not revive the source context.
   * Host/owner cleanup can cancel it; physical work remains tracked until it settles.
   */
  async observe(
    environment: Environment,
    name: string,
    operation: number,
    source: Context,
    input: unknown,
  ): Promise<void> {
    source = issuedContext(source, this.session);
    const definition = environment.orb.definition.hooks?.[name];
    if (!definition) refuse(Errors.Invalid.Hook, name);
    if (!source.invocation) throw new TembraError(Errors.Forbidden.ObservationSource);
    const admitted = this.session.kernel.command(KernelOp.BeginHookObservation, {
      source: source.invocation.id,
      orb: environment.orb.info.id,
      operation,
      ...(environment.object ? { object: environment.object.id } : {}),
      hook: name,
    });
    await this.session.track(
      this.session.calls.root(
        async () => {
          try {
            const context = new Context(
              this.session,
              admitted.invocation.root,
              admitted.invocation,
            );
            const participants = this.participants(admitted.plan);
            await definition.run(context, input, participants);
          } finally {
            this.session.lifecycle.finishCall(admitted.invocation.id);
          }
        },
        false,
        admitted.invocation.root,
      ),
    );
  }

  /** Signal to the composer when a captured participant is retired before dispatch. */
  private participants(plan: readonly number[]): Participant[] {
    return plan.map((operation) => async (ctx, input, next) => {
      if (this.session.kernel.command(KernelOp.ContributionRevoked, { operation })) {
        checkedContext(ctx, this.session);
        return skipParticipant;
      }
      return this.runContribution(operation, ctx, input, next);
    });
  }

  /** Execute a participant from either adapter under its own managed orb invocation. */
  async runContribution(
    operation: number,
    ctx: Context,
    input: unknown,
    next?: (input: unknown) => Promise<unknown>,
  ): Promise<unknown> {
    ctx = checkedContext(ctx, this.session);
    const contributor = this.operations.get(operation);
    if (!contributor) {
      const native = this.session.options.native;
      if (native?.hasContribution?.(operation) && native.contribute)
        return native.contribute(operation, ctx, input);
      throw new TembraError(Errors.Gone.Contribution);
    }
    const scope = contributor.orb.scope;
    if (!scope) throw new TembraError(Errors.Unavailable.OrbScope);
    return this.session.calls.owned(
      scope,
      operation,
      (entered) => contributor.handler(entered, input, next),
      ctx,
    );
  }

  /** Clean up a retired version before removing its callbacks. */
  retire(id: number): void {
    const scopes = this.session.kernel.command(KernelOp.ScopesForOrb, { orb: id });
    const cleanup = this.session.programs.cleanupScopes(scopes);
    this.session.track(
      cleanup.finally(() => this.dispose(id)),
      true,
    );
  }

  /** Physically close an Orb whose scopes have already been released. */
  async dispose(id: number): Promise<void> {
    try {
      const record = this.records.get(id);
      if (record) await disposeDefinitions([record.definition]);
    } finally {
      for (const [operation, contribution] of this.operations)
        if (contribution.orb.info.id === id) this.operations.delete(operation);
      this.records.delete(id);
      this.#ready.delete(id);
    }
  }
}
