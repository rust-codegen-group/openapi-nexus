import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import test from "node:test";
import * as sdk from "message-pack-exports-fixture/messagepack";
import * as strict from "message-pack-exports-strict/messagepack";

const max = Number.MAX_SAFE_INTEGER;
const packet = { count: max, "raw-data": Uint8Array.of(0, 255, 128) };
const empty = { count: -max, "raw-data": new Uint8Array() };
const scalars = {
  label: "雨", flag: true, ratio: -0.25, narrow: 1.5, small: -(2 ** 31),
  mode: "beta-mode", level: -3, weights: { ["__proto__"]: 42, a: -1 },
  stamp: "2026-01-01T00:00:00Z",
};
const cases = [
  ["count", sdk.encodeCount, sdk.decodeCount, -max],
  ["mode", sdk.encodeMode, sdk.decodeMode, "beta-mode"],
  ["binary", sdk.encodePayloadBytes, sdk.decodePayloadBytes, packet["raw-data"]],
  ["packet", sdk.encodePacket, sdk.decodePacket, packet],
  ["family", sdk.encodeFamily, sdk.decodeFamily, { child: null }],
  ["ordered", sdk.encodeNamedMap, sdk.decodeNamedMap, { z: 3, id: 1, a: 2 }],
  ["omitted", sdk.encodeEnvelope, sdk.decodeEnvelope, { items: [empty], revision: null }],
  ["nil", sdk.encodeEnvelope, sdk.decodeEnvelope,
    { items: [empty, packet], revision: null, "maybe-count": null }],
  ["choice", sdk.encodeChoice, sdk.decodeChoice, { kind: "variant-a", value: 7, "opt-note": null }],
  ["scalars", sdk.encodeScalars, sdk.decodeScalars, scalars],
  ["extra", sdk.encodeExtensible, sdk.decodeExtensible, { name: "ok", bonus: 8 }],
];

if (process.env.WIRE_ACTION === "write") {
  test("write messages", writeMessages);
  test("reject invalid models", rejectInvalidModels);
  test("reject lossy float32 integers without restricting floating-point values", checkFloat32);
  test("require named dictionary keys", checkNamedMap);
  test("distinguish omitted and nullable referenced objects", checkNullableObjects);
} else {
  assert.equal(process.env.WIRE_ACTION, "read");
  test("read peer messages", readMessages);
  test("reject invalid messages", rejectInvalidMessages);
  test("check unknown fields under both policies", checkUnknownFields);
}

function writeMessages() {
  for (const [name, encode, , value] of cases) {
    const bytes = encode(value);
    assert.ok(bytes instanceof Uint8Array);
    writeFileSync(`wire/typescript/${name}`, bytes);
  }
}

function checkFloat32() {
  for (const narrow of [2 ** 24 + 1, -(2 ** 24 + 1), 2 ** 60 + 256]) {
    assert.throws(() => sdk.encodeScalars({ ...scalars, narrow }), sdk.MessagePackError);
  }
  for (const narrow of [2 ** 24, 2 ** 24 + 2, 2 ** 60, -0, 0.1]) {
    const decoded = sdk.decodeScalars(sdk.encodeScalars({ ...scalars, narrow }));
    assert.equal(decoded.narrow, Math.fround(narrow));
    assert.equal(sdk.decodeScalars(sdk.encodeScalars(decoded)).narrow, decoded.narrow);
  }
}

function checkNamedMap() {
  for (const codec of [sdk, strict]) {
    const map = { id: 1, extra: 2 };
    assert.deepEqual(structuredClone(codec.decodeNamedMap(codec.encodeNamedMap(map))), map);
    assert.throws(() => codec.encodeNamedMap({ extra: 2 }), codec.MessagePackError);
    assert.throws(() => codec.encodeNamedMap({ id: "1" }), codec.MessagePackError);
    assert.throws(() => codec.decodeNamedMap(Uint8Array.of(0x80)), codec.MessagePackError);

    const holder = { values: { id: 7 } };
    assert.deepEqual(structuredClone(codec.decodeMapHolder(codec.encodeMapHolder(holder))), holder);
    assert.throws(() => codec.encodeMapHolder({ values: {} }), codec.MessagePackError);
    const missingId = Buffer.from("81a676616c75657380", "hex");
    assert.throws(() => codec.decodeMapHolder(missingId), codec.MessagePackError);
  }
}

function checkNullableObjects() {
  assert.equal(sdk.decodeMaybeChild(sdk.encodeMaybeChild(null)), null);
  for (const value of [{}, { child: null }, { child: { id: 1 } }]) {
    assert.deepEqual(structuredClone(sdk.decodeFamily(sdk.encodeFamily(value))), value);
  }
  assert.throws(() => sdk.encodeFamily({ child: {} }), sdk.MessagePackError);
}

function readMessages() {
  for (const producer of ["rust", "httpx", "requests"]) {
    for (const [name, , decode, expected] of cases) {
      const path = `wire/${producer}/${name}`;
      // Dictionary prototypes aren't wire data. Preserve bytes and check all own keys.
      const decoded = decode(readFileSync(path));
      assert.deepEqual(structuredClone(decoded), expected, path);
      if (name === "ordered") assert.deepEqual(Object.keys(decoded), ["z", "id", "a"], path);
    }
  }
}

function rejectInvalidMessages() {
  assert.equal(sdk.decodeScalars(readFileSync("wire/httpx/exact")).narrow, 2 ** 24 + 2);
  assert.throws(() => sdk.decodeScalars(readFileSync("wire/httpx/rounded")), sdk.MessagePackError);
  assert.throws(() => sdk.decodeScalars(readFileSync("wire/httpx/unsafe-number")), sdk.MessagePackError);
  for (const line of readFileSync("invalid.txt", "utf8").trim().split(/\r?\n/)) {
    const [schema, hex] = line.split(" ");
    assert.throws(() => sdk[`decode${schema}`](Buffer.from(hex, "hex")), sdk.MessagePackError, line);
  }
}

function checkUnknownFields() {
  const future = { ...packet, future: NaN };
  assert.deepEqual(structuredClone(sdk.decodePacket(sdk.encodePacket(future))), packet);
  assert.throws(() => strict.encodePacket(future), strict.MessagePackError);
  for (const [decode, reject, hex, expected] of [
    [sdk.decodeChoice, strict.decodeChoice, "82a17890a46b696e64a976617269616e742d62", { kind: "variant-b" }],
    [sdk.decodePacket, strict.decodePacket, "83a17890a5636f756e7401a87261772d64617461c400",
      { count: 1, "raw-data": new Uint8Array() }],
  ]) {
    const bytes = Buffer.from(hex, "hex");
    assert.deepEqual(structuredClone(decode(bytes)), expected);
    assert.throws(() => reject(bytes), strict.MessagePackError);
  }
  const extra = strict.decodeExtensible(readFileSync("wire/rust/extra"));
  assert.deepEqual(structuredClone(extra), { name: "ok", bonus: 8 });
}

function rejectInvalidModels() {
  for (const value of [true, max + 1, -max - 1, 1.5]) {
    assert.throws(() => sdk.encodeCount(value), sdk.MessagePackError);
  }
  for (const fields of [
    { level: 3 }, { mode: "other" }, { narrow: 1e100 }, { ratio: NaN },
    { small: 2 ** 31 }, { weights: { x: max + 1 } },
  ]) {
    assert.throws(() => sdk.encodeScalars({ ...scalars, ...fields }), sdk.MessagePackError);
  }
  assert.throws(() => sdk.encodePacket({ ...packet, "raw-data": [1] }), sdk.MessagePackError);
  assert.throws(() => sdk.encodeChoice({ kind: "other" }), sdk.MessagePackError);
  assert.throws(() => sdk.encodeEnvelope({ items: [], revision: null, seq: null }), sdk.MessagePackError);
}
