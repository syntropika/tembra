/** Checked state codecs shared by the component kernel and its host scope. */
import { Code, Reason } from "../../bridge/identifiers.ts";
import { isDescriptor } from "../../error.ts";
import { check, encode, VALUE_LIMIT } from "../codec.ts";
import { query, type ContractPort, type ExecutionScope } from "../types.ts";
import { lift, type Signature } from "../wit-shape.ts";

/** A state role resolved from the component's real WIT, never from an import's name. */
export interface StateBinding {
  readonly binding: string;
  readonly init: string;
  readonly version: number;
  readonly schema: string;
  readonly initial: number;
  readonly validate: number;
  readonly current: number;
  readonly read: number;
  readonly apply: number;
}

/** Normalize the portable float profile after conversion from trusted component bindings. */
function normalized(value: unknown): unknown {
  if (typeof value === "number") return Object.is(value, -0) ? 0 : value;
  if (Array.isArray(value)) return value.map(normalized);
  if (ArrayBuffer.isView(value)) {
    if (value instanceof DataView) throw new TypeError("State cannot retain a DataView");
    return Array.from(value as unknown as ArrayLike<unknown>, normalized);
  }
  if (value !== null && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([key, child]) => [key, normalized(child)]),
    );
  return value;
}

/** Retain domain values while every private boundary uses the checked decimal-string wire. */
export class ComponentState {
  /** Bind codecs to the verified role and locally compiled function shapes. */
  constructor(
    readonly service: string,
    readonly binding: StateBinding,
    readonly contract: ContractPort,
    readonly signatures: ReadonlyMap<number, Signature>,
  ) {}

  /** Normalize a component initializer before validating its retained representation. */
  initial(value: unknown): unknown {
    return this.wire(normalized(value));
  }

  /** Serve checked state operations under the active callback's host authority. */
  serve(name: string, args: readonly unknown[], execution: ExecutionScope, id: number): unknown {
    const read = () => {
      const snapshot = execution.sync({ operation: "state.read", id }) as {
        value: unknown;
        owner: string;
        revision: string;
      };
      return {
        cursor: { owner: snapshot.owner, revision: snapshot.revision },
        value: snapshot.value,
      };
    };
    let answer: unknown;
    if (name === "current" && args.length === 0)
      answer = execution.sync({ operation: "state.current", id });
    else if (name === "read" && args.length === 0) answer = read();
    else if (name === "apply" && args.length === 2) {
      const shape = this.signatures.get(this.binding.apply);
      const captured = encode(normalized(args), VALUE_LIMIT, shape?.params);
      const wire = JSON.parse(check(this.contract, this.binding.apply, true, captured).text) as [
        { owner: string; revision: string },
        unknown,
      ];
      try {
        answer = execution.sync({
          operation: "state.apply",
          id,
          expected: wire[0],
          change: wire[1],
        });
      } catch (error) {
        if (
          !isDescriptor(error) ||
          !(
            error.code === Code.Cancelled ||
            (error.code === Code.Conflict && error.reason === Reason.StateRevision)
          )
        )
          throw error;
        answer = { tag: "retained", val: read() };
      }
    } else throw new Error("Unknown typed state function");
    const slot = this.binding[name as "current" | "read" | "apply"];
    const checked = check(this.contract, slot, false, encode(answer));
    return lift(this.signatures.get(slot)?.result, JSON.parse(checked.text));
  }

  /** Validate and lift a snapshot without interpreting ordinary strings as integers. */
  domain(value: unknown): unknown {
    const checked = check(this.contract, this.binding.initial, false, encode(value));
    return lift(this.signatures.get(this.binding.initial)?.result, JSON.parse(checked.text));
  }

  /** Capture domain state with its exact initial-result signature. */
  wire(value: unknown): unknown {
    const encoded = encode(value, VALUE_LIMIT, this.signatures.get(this.binding.initial)?.result);
    return JSON.parse(check(this.contract, this.binding.initial, false, encoded).text);
  }

  /** Apply a checked field/list patch using the contract engine's shared implementation. */
  apply(current: unknown, patch: unknown): unknown {
    const candidate = query<unknown>(this.contract, {
      kind: "state",
      service: this.service,
      action: "apply",
      value: this.wire(current),
      patch,
    });
    return this.domain(candidate);
  }
}
