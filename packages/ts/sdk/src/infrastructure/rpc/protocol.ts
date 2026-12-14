import { RpcOp } from "../../bridge/protocol.ts";
import { TembraError } from "../../error.ts";
import { Errors } from "../../errors.ts";
import type { Wire } from "./channel.ts";
import { resource } from "./resources.ts";

/** Wire values for connection negotiation and byte streams. */
export const RPC_VERSION = 2;

export const STREAM_PULL = "pull";
export const STREAM_END = "stream-end";

export const CHUNK_TAG = 0xff;
export const CHUNK_HEADER = 9;
export const MAX_CHUNK_FRAME = 65_536;

/** Validate a request's wire IDs and control payload before it can use reserved capacity. */
export function validateRequest(message: Wire, frameLimit: number): void {
  const { id, op, payload } = message;
  const positive = (value: unknown) =>
    typeof value === "number" && Number.isSafeInteger(value) && value > 0;
  switch (op) {
    case RpcOp.Hello:
      if (id === undefined && payload?.version === RPC_VERSION && positive(payload.maxFrame))
        return;
      break;
    case RpcOp.Cancel:
    case RpcOp.Accept:
      if (id === undefined && positive(payload?.id)) return;
      break;
    case STREAM_PULL:
      if (
        id === undefined &&
        positive(payload?.id) &&
        positive(payload.bytes) &&
        payload.bytes <= Math.min(frameLimit, MAX_CHUNK_FRAME) - CHUNK_HEADER
      )
        return;
      break;
    case RpcOp.Release:
      if (positive(id) && positive(payload?.reference)) {
        if (Object.hasOwn(payload, "resource")) resource(payload.resource);
        return;
      }
      break;
    default:
      if (positive(id) && typeof op === "string") return;
  }
  throw new TembraError(Errors.Invalid.RpcRequest);
}
