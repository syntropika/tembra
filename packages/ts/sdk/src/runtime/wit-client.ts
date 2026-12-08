/** Generated clients use checked WIT delivery on their reference's existing transport. */
import type { CapturedInvocation, ResourceCapability } from "#tembra-adapters";
import type { DynamicReference, ReferenceBase, StatefulReference } from "../authoring/types.ts";
import { bindingName } from "../interpreter/component/names.ts";
import { resourceRoles, resourceDataFunction } from "../interpreter/component/resources.ts";
import type { GraphFunction, TypeGraph } from "../interpreter/component/values.ts";
import { encode, VALUE_LIMIT } from "../interpreter/codec.ts";
import { shapes } from "../interpreter/wit-shape.ts";
import { witDecoders, witValueError, type WitDecoder } from "./wit-values.ts";
import { witReference } from "./wit-state.ts";
import { Context, context, isContext } from "./context.ts";
import { referenceOrigin } from "./references.ts";
import { checkSignal } from "./signals.ts";

/** Public ownership operations of a provider-issued WIT resource. */
export interface WitResource {
  readonly resourceType: string;
  /** Release this resource through its existing SDK owner. */
  release(): void;
}

/** Build-time checked metadata retained by generated WIT clients. */
export interface WitClientSchema extends TypeGraph {
  readonly imports?: readonly { readonly binding: string; readonly contract?: string }[];
  readonly identity: string;
  readonly signature: string;
  readonly resources: Readonly<Record<string, number>>;
  readonly functions: Readonly<Record<string, GraphFunction>>;
  readonly state?: NonNullable<GraphFunction["result"]>;
}

/** An awaitable invocation of one generated, precisely typed WIT signature. */
export interface WitClient<Reference extends ReferenceBase> {
  readonly reference: Reference;
  call<T>(method: string, args: readonly unknown[]): Promise<T>;
}

const owners = new WeakMap<object, { owner: ResourceCapability; session: object }>();
const finalizer =
  typeof FinalizationRegistry === "undefined"
    ? undefined
    : new FinalizationRegistry<ResourceCapability>((owner) => owner.close());

/** Internal backend for the same generated wrappers and SDK resource capabilities. */
export interface WitClientBackend {
  readonly identity: object;
  /** Keep decoding inside the operation's existing cancellation and physical ownership scope. */
  run<T>(
    supplied: Context | undefined,
    operation: (context: Context | undefined) => Promise<T>,
  ): Promise<T>;
  /** Deliver through the backend selected by this issued reference. */
  invoke(
    method: string,
    args: unknown[],
    capture: CapturedInvocation,
    context?: Context,
  ): Promise<string | undefined>;
}

const backends = new WeakMap<object, (schema: WitClientSchema) => WitClientBackend>();

/** Attach RPC delivery metadata to an issued reference; this grants no resource authority. */
export function bindWitReference(
  reference: object,
  backend: (schema: WitClientSchema) => WitClientBackend,
): void {
  backends.set(reference, backend);
}

const decoders = new WeakMap<WitClientSchema, ReturnType<typeof witDecoders>>();

/** Bind typed wrappers to an SDK reference without creating another capability protocol. */
export function witClient<State>(
  reference: DynamicReference,
  schema: WitClientSchema & { readonly state: NonNullable<WitClientSchema["state"]> },
): WitClient<StatefulReference<State>>;
export function witClient(
  reference: DynamicReference,
  schema: WitClientSchema & { readonly state?: undefined },
): WitClient<ReferenceBase>;
export function witClient(
  reference: DynamicReference,
  schema: WitClientSchema,
): WitClient<ReferenceBase> {
  let decode = decoders.get(schema);
  if (!decode) {
    decode = witDecoders(schema);
    decoders.set(schema, decode);
  }
  const state = schema.state === undefined ? undefined : decode(schema.state);
  const wrapped = witReference(reference, state);
  const remote = backends.get(reference)?.(schema);
  if (remote) return { reference: wrapped, call: resourceClient(schema, remote, decode) };
  if (Object.keys(schema.resources).length === 0) {
    const results = new Map(
      Object.entries(schema.functions).map(([name, fn]) => [name, decode(fn.result)]),
    );
    return {
      reference: wrapped,
      /** Decode the local reference's data result. */
      async call<T>(method: string, args: readonly unknown[]): Promise<T> {
        const result = results.get(method);
        if (!result) throw new Error(`Unknown WIT function ${method}`);
        return result(await reference[method](...args), "domain") as T;
      },
    };
  }
  return { reference: wrapped, call: resourceClient(schema, localBackend(reference), decode) };
}

/** Keep resource delivery in the local reference's existing physical and cancellation scope. */
function localBackend(reference: DynamicReference): WitClientBackend {
  const { session, record } = referenceOrigin(reference);
  return {
    identity: session,
    run(supplied, operation) {
      const selected = supplied ? context(supplied, session) : record.context;
      return selected
        ? session.calls.observe(operation(selected), selected.signal)
        : session.calls.root(
            (ctx) => session.calls.observe(operation(ctx), ctx.signal),
            false,
            undefined,
            record.address.principal,
          );
    },
    async invoke(method, args, capture, ctx) {
      await session.calls.invokePhysical(
        capture.receiver ? capture.receiver.reference : record,
        method,
        args,
        ctx!,
        capture,
      );
      return capture.output?.text;
    },
  };
}

/** Encode, move and decode once for both local and RPC capability delivery. */
function resourceClient(
  schema: WitClientSchema,
  backend: WitClientBackend,
  decode: (type: GraphFunction["result"]) => WitDecoder,
): WitClient<ReferenceBase>["call"] {
  const session = backend.identity;
  const compile = shapes(schema);
  const functions = new Map(
    Object.entries(schema.functions).map(([name, fn]) => {
      const roles = resourceRoles(schema, schema.identity, { ...fn, name });
      if (roles.stream) throw new Error("Generated clients do not support stream results");
      const data = resourceDataFunction(fn, roles);
      return [name, { roles, shape: compile(data), decode: decode(data.result), fn }] as const;
    }),
  );
  /** Wrap one existing owner; its methods continue to call on its own admission claim. */
  const wrap = (owner: ResourceCapability): WitResource => {
    const value: WitResource & Record<string, unknown> = {
      resourceType: `${owner.nominal.interface}#${owner.nominal.name}`,
      release() {
        finalizer?.unregister(value);
        owner.close();
      },
    };
    owners.set(value, { owner, session });
    finalizer?.register(value, owner, value);
    for (const [name, { roles }] of functions) {
      if (roles.receiver?.name === owner.nominal.name && roles.member) {
        const method = schema.javascriptNames[roles.member] ?? bindingName(roles.member, false);
        value[method] = (...args: unknown[]) => invoke(name, args, owner);
      }
    }
    return value;
  };
  /** Keep cancellation observable while physical settlement retains the existing owners. */
  const invoke = async (
    name: string,
    supplied: readonly unknown[],
    receiver?: ResourceCapability,
  ): Promise<unknown> => {
    const selected = functions.get(name);
    if (!selected) throw new Error(`Unknown WIT function ${name}`);
    const { roles, shape } = selected;
    const args = [...supplied];
    const count = selected.fn.params.length - Number(Boolean(roles.receiver));
    if (args.length === count + 1 && args[count] === undefined) args.pop();
    const last = args.at(-1);
    const ctx = isContext(last) ? (args.pop() as Context) : undefined;
    const moved: ResourceCapability[] = [];
    let accepted = false;
    const call = async (ctx: Context | undefined): Promise<unknown> => {
      let capture: CapturedInvocation | undefined;
      try {
        const arguments_ = roles.arguments
          ? (roles.arguments(args, (nominal, value) => {
              const held =
                typeof value === "object" && value !== null ? owners.get(value) : undefined;
              if (
                !held ||
                held.session !== session ||
                held.owner.nominal.interface !== nominal.interface ||
                held.owner.nominal.name !== nominal.name
              )
                throw new Error("Expected an SDK resource of the exact nominal type and host");
              const owner = held.owner.move();
              finalizer?.unregister(value as object);
              moved.push(owner);
              return moved.length - 1;
            }) as unknown[])
          : args;
        const input = encode(arguments_, VALUE_LIMIT, shape.params);
        capture = {
          signature: schema.signature,
          input,
          ...(receiver ? { receiver } : {}),
          ...(moved.length
            ? {
                arguments: {
                  owners: moved,
                  get accepted() {
                    return accepted;
                  },
                  accept() {
                    accepted = true;
                  },
                },
              }
            : {}),
        };
        const text = await backend.invoke(name, arguments_ as unknown[], capture, ctx);
        if (ctx) checkSignal(ctx.signal);
        if (text === undefined)
          throw new Error("Provider does not support the matching WIT capability signature");
        let parsed: unknown;
        try {
          parsed = JSON.parse(text);
        } catch {
          throw witValueError("$", "invalid WIT result JSON");
        }
        const value = selected.decode(parsed, "wire");
        const capabilities = capture.capabilities ?? [];
        const consumed = roles.result ? new Set<number>() : undefined;
        const result = roles.result
          ? roles.result(value, (nominal, index) => {
              if (typeof index !== "number" || !Number.isInteger(index) || consumed!.has(index))
                throw new Error("An owned result must redeem each attachment exactly once");
              const owner = capabilities[index];
              if (
                owner?.kind !== "resource" ||
                owner.nominal.interface !== nominal.interface ||
                owner.nominal.name !== nominal.name
              )
                throw new Error("Resource has another nominal type");
              consumed!.add(index);
              return wrap(owner);
            })
          : value;
        if ((consumed?.size ?? 0) !== capabilities.length)
          throw new Error("Unused result capability attachment");
        return selected.fn.result == null ? undefined : result;
      } catch (error) {
        for (const capability of capture?.capabilities ?? []) capability.close();
        throw error;
      } finally {
        if (!accepted) for (const owner of moved) owner.close();
      }
    };
    // The physical operation performs delivery checks and closes undelivered owners even if
    // cancellation wins the observation race before the provider publishes its result.
    return backend.run(ctx, call);
  };
  return <T>(name: string, args: readonly unknown[]) => invoke(name, args) as Promise<T>;
}
