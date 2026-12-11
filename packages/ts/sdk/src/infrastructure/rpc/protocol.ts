/** Wire values for connection negotiation and byte streams. */
export const RPC_VERSION = 2;

export const STREAM_PULL = "pull";
export const STREAM_END = "stream-end";

export const CHUNK_TAG = 0xff;
export const CHUNK_HEADER = 9;
export const MAX_CHUNK_FRAME = 65_536;
