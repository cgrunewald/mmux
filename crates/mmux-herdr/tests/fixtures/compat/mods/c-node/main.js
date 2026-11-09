// `buffer` and `crypto`, the subset gpui-kit.d.ts declares (GK:22057, 22076). Every check throws on a mismatch.
import { View, div } from "gpui-kit";
import { Buffer } from "buffer";
import crypto, { createHash, randomBytes, randomUUID, webcrypto } from "crypto";

function eq(what, got, want) {
  if (got !== want) throw new Error(`${what}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
}

export default class Node extends View {
  init() {
    eq("base64 decode", Buffer.from("aGVsbG8=", "base64").toString(), "hello");
    eq("utf8 → hex", Buffer.from("héllo").toString("hex"), "68c3a96c6c6f");
    eq("hex → utf8", Buffer.from("68c3a96c6c6f", "hex").toString("utf8"), "héllo");
    eq("bytes → base64", Buffer.from([1, 2, 255]).toString("base64"), "AQL/");
    eq("whitespace in base64", Buffer.from("AQ\nL/", "base64").length, 3);
    eq("alloc", Buffer.alloc(3).length, 3);
    eq("a Uint8Array", Buffer.from("x") instanceof Uint8Array, true);
    eq("sha256 hex", createHash("sha256").update("abc").digest("hex"),
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    eq("sha256 of bytes, chained updates", createHash("sha256").update(Buffer.from("a")).update("bc").digest("hex"),
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    const raw = createHash("sha256").update("").digest();
    eq("raw digest is a Buffer", raw instanceof Buffer && raw.length, 32);
    eq("sha512 base64 length", createHash("sha512").update("x").digest("base64").length, 88);
    let threw = false;
    try { createHash("md4"); } catch { threw = true; }
    eq("unknown algorithm throws", threw, true);
    eq("randomBytes", randomBytes(8).length, 8);
    eq("randomUUID", /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(randomUUID()), true);
    const words = new Uint32Array(4);
    eq("getRandomValues returns its array", webcrypto.getRandomValues(words), words);
    eq("default export", crypto.createHash, createHash);
    this.ok = true;
  }
  render() {
    return div().child(this.ok ? "node ok" : "node pending");
  }
}
