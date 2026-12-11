/** Prefix test stdio frames with their byte length so arbitrary stream data stays intact. */
export function frameHeader(frame: Uint8Array): Uint8Array {
  const header = new Uint8Array(4);
  new DataView(header.buffer).setUint32(0, frame.length, true);
  return header;
}

/** Recover whole transport frames from pipe reads with unrelated boundaries. */
export async function readFrames(
  input: ReadableStream<Uint8Array>,
  receive: (frame: Uint8Array) => void,
): Promise<void> {
  const reader = input.getReader();
  let pending = new Uint8Array();
  try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) break;
      const bytes = new Uint8Array(pending.length + chunk.value.length);
      bytes.set(pending);
      bytes.set(chunk.value, pending.length);
      const view = new DataView(bytes.buffer);
      let offset = 0;
      while (offset + 4 <= bytes.length) {
        const length = view.getUint32(offset, true);
        if (length > 65_536) throw new Error("Oversized test transport frame");
        const end = offset + 4 + length;
        if (end > bytes.length) break;
        receive(bytes.subarray(offset + 4, end));
        offset = end;
      }
      pending = bytes.slice(offset);
    }
    if (pending.length) throw new Error("Incomplete test transport frame");
  } finally {
    reader.releaseLock();
  }
}
