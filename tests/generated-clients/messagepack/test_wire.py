"""Native consumers of both standalone Python packages and their peers' bytes."""

import os
import unittest
from pathlib import Path

import msgpack
from interop import messagepack as sdk
from strict import messagepack as strict

MAX = 2**53 - 1
PACKET = {"count": MAX, "raw-data": b"\x00\xff\x80"}
EMPTY = {"count": -MAX, "raw-data": b""}
SCALARS = {
    "label": "雨",
    "flag": True,
    "ratio": -0.25,
    "narrow": 1.5,
    "small": -(2**31),
    "mode": "beta-mode",
    "level": -3,
    "weights": {"__proto__": 42, "a": -1},
    "stamp": "2026-01-01T00:00:00Z",
}
CASES = [
    ("count", sdk.encode_count, sdk.decode_count, -MAX),
    ("mode", sdk.encode_mode, sdk.decode_mode, "beta-mode"),
    ("binary", sdk.encode_payload_bytes, sdk.decode_payload_bytes, PACKET["raw-data"]),
    ("packet", sdk.encode_packet, sdk.decode_packet, PACKET),
    ("family", sdk.encode_family, sdk.decode_family, {"child": None}),
    ("ordered", sdk.encode_named_map, sdk.decode_named_map, {"z": 3, "id": 1, "a": 2}),
    (
        "omitted",
        sdk.encode_envelope,
        sdk.decode_envelope,
        {"items": [EMPTY], "revision": None},
    ),
    (
        "nil",
        sdk.encode_envelope,
        sdk.decode_envelope,
        {"items": [EMPTY, PACKET], "revision": None, "maybe-count": None},
    ),
    (
        "choice",
        sdk.encode_choice,
        sdk.decode_choice,
        {"kind": "variant-a", "value": 7, "opt-note": None},
    ),
    ("scalars", sdk.encode_scalars, sdk.decode_scalars, SCALARS),
    ("extra", sdk.encode_extensible, sdk.decode_extensible, {"name": "ok", "bonus": 8}),
]


class Write(unittest.TestCase):
    def test_float32_integer_inputs_must_be_exact(self):
        for value in (2**24, 2**24 + 2):
            with self.subTest(value=value):
                message = sdk.encode_scalars({**SCALARS, "narrow": value})
                self.assertEqual(sdk.decode_scalars(message)["narrow"], value)

        with self.assertRaises(sdk.MessagePackError):
            sdk.encode_scalars({**SCALARS, "narrow": 2**24 + 1})

        # Floating-point inputs, unlike integers, may round to the nearest f32.
        message = sdk.encode_scalars({**SCALARS, "narrow": float(2**24 + 1)})
        self.assertEqual(msgpack.unpackb(message, raw=False)["narrow"], 2**24)

    def test_encode(self):
        dest = Path("wire", os.environ["BACKEND"])
        for name, encode, _, value in CASES:
            with self.subTest(name=name):
                message = encode(value)
                self.assertIsInstance(message, bytes)
                (dest / name).write_bytes(message)

        # A non-SDK sender can put uint64(2**53 + 1) in a double field.
        # All readers must reject this integer marker before rounding it.
        (dest / "unsafe-number").write_bytes(
            msgpack.packb({**SCALARS, "ratio": MAX + 2})
        )
        for name, narrow in [("rounded", 2**24 + 1), ("exact", 2**24 + 2)]:
            (dest / name).write_bytes(msgpack.packb({**SCALARS, "narrow": narrow}))


class Read(unittest.TestCase):
    def test_nullable_object_reference(self):
        for value in ({}, {"child": None}, {"child": {"id": 1}}):
            with self.subTest(value=value):
                message = sdk.encode_family(value)
                self.assertEqual(msgpack.unpackb(message, raw=False), value)
                self.assertEqual(sdk.decode_family(message), value)
        self.assertEqual(sdk.encode_maybe_child(None), b"\xc0")
        self.assertIsNone(sdk.decode_maybe_child(b"\xc0"))

    def test_required_keys_in_typed_maps(self):
        for codec in (sdk, strict):
            self.assertEqual(codec.NamedMap.__required_keys__, {"id"})
            value = {"id": 0, "bonus": 42}
            message = codec.encode_named_map(value)
            self.assertEqual(msgpack.unpackb(message, raw=False), value)
            self.assertEqual(codec.decode_named_map(message), value)
            for invalid in ({}, {"bonus": 42}, {"id": True}, {"id": 0, "bonus": "bad"}):
                with self.subTest(codec=codec.__name__, value=invalid):
                    with self.assertRaises(codec.MessagePackError):
                        codec.encode_named_map(invalid)
                    with self.assertRaises(codec.MessagePackError):
                        codec.decode_named_map(msgpack.packb(invalid))

    def test_required_keys_in_inline_maps(self):
        for codec in (sdk, strict):
            value = {"values": {"id": 7}}
            self.assertEqual(
                codec.decode_map_holder(codec.encode_map_holder(value)), value
            )
            with self.assertRaises(codec.MessagePackError):
                codec.encode_map_holder({"values": {}})
            with self.assertRaises(codec.MessagePackError):
                codec.decode_map_holder(msgpack.packb({"values": {}}))

    def test_decode_peers_and_check_maps_and_native_bin(self):
        for producer in ("rust", "typescript", "httpx", "requests"):
            for name, _, decode, expected in CASES:
                with self.subTest(producer=producer, name=name):
                    message = Path("wire", producer, name).read_bytes()
                    decoded = decode(message)
                    self.assertEqual(decoded, expected)
                    # No schema projection: raw=False distinguishes bin from str, and
                    # dict equality checks the exact wire keys without imposing order.
                    raw = msgpack.unpackb(message, raw=False)
                    self.assertEqual(raw, expected)
                    if name == "ordered":
                        self.assertEqual(list(raw), ["z", "id", "a"])
                        self.assertEqual(list(decoded), list(raw))

    def test_reject_invalid_messages(self):
        exact = sdk.decode_scalars(Path("wire/httpx/exact").read_bytes())
        self.assertEqual(exact["narrow"], 2**24 + 2)
        with self.assertRaises(sdk.MessagePackError):
            sdk.decode_scalars(Path("wire/httpx/rounded").read_bytes())
        with self.assertRaises(sdk.MessagePackError):
            sdk.decode_scalars(Path("wire/httpx/unsafe-number").read_bytes())
        for line in Path("invalid.txt").read_text().splitlines():
            schema, data, reason = line.split(maxsplit=2)
            decode = getattr(sdk, f"decode_{schema.lower()}")
            with self.subTest(reason=reason), self.assertRaises(sdk.MessagePackError):
                decode(bytes.fromhex(data))

    def test_reject_invalid_models(self):
        for encode, value in [
            (sdk.encode_count, True),
            (sdk.encode_count, MAX + 1),
            (sdk.encode_count, -MAX - 1),
            (sdk.encode_packet, {**PACKET, "raw-data": [1]}),
            (sdk.encode_envelope, {"items": [], "revision": None, "seq": None}),
            (sdk.encode_choice, {"kind": "other"}),
            (sdk.encode_extensible, {"name": "x", "a": True}),
        ]:
            with self.subTest(value=value), self.assertRaises(sdk.MessagePackError):
                encode(value)
        for key, value in [
            ("mode", "other"),
            ("level", 3),
            ("ratio", float("nan")),
            ("narrow", 1e100),
            ("small", 2**31),
            ("weights", {"x": MAX + 1}),
        ]:
            with self.subTest(key=key), self.assertRaises(sdk.MessagePackError):
                sdk.encode_scalars({**SCALARS, key: value})

    def test_unknown_fields_and_typed_extras(self):
        extra = {**PACKET, "future": float("nan")}
        self.assertEqual(sdk.decode_packet(sdk.encode_packet(extra)), PACKET)
        with self.assertRaises(strict.MessagePackError):
            strict.encode_packet(extra)
        for normal, reject, value in [
            (sdk.decode_choice, strict.decode_choice, {"kind": "variant-b"}),
            (sdk.decode_packet, strict.decode_packet, PACKET),
        ]:
            message = msgpack.packb({"future": [1, {}], **value}, use_bin_type=True)
            self.assertEqual(normal(message), value)
            with self.assertRaises(strict.MessagePackError):
                reject(message)
        self.assertEqual(
            strict.decode_extensible(Path("wire/rust/extra").read_bytes()),
            {"name": "ok", "bonus": 8},
        )
