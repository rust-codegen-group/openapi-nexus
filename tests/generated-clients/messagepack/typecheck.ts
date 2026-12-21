import {
  decodeChoice, decodeEnvelope, decodeFamily, decodeNamedMap, decodePacket, encodeCount,
  encodeEnvelope, encodeFamily, encodeMapHolder, encodeMaybeChild, encodeNamedMap, encodePacket,
} from "message-pack-exports-fixture/messagepack";

const packet = encodePacket({ count: 1, "raw-data": new Uint8Array() });
const binary: Uint8Array = decodePacket(packet)["raw-data"];
const message: Uint8Array = encodeEnvelope({ items: [], revision: null, "maybe-count": null });
const revision: number | null = decodeEnvelope(message).revision;
const named = decodeNamedMap(encodeNamedMap({ id: 1, other: 2 }));
const id: number = named.id;
encodeMapHolder({ values: { id: 7 } });
const child: { readonly id: number } | null | undefined = decodeFamily(encodeFamily({})).child;
encodeFamily({ child: null });
encodeFamily({ child: { id: 1 } });
encodeMaybeChild(null);
const choice = decodeChoice(binary);
if (choice.kind === "variant-a") {
  const value: number = choice.value;
}

// @ts-expect-error Explicit binary fields aren't base64 strings.
encodePacket({ count: 1, "raw-data": "AQ==" });
// @ts-expect-error Nullable doesn't make a required field optional.
encodeEnvelope({ items: [] });
// @ts-expect-error The Count alias must remain numeric.
encodeCount("1");
// @ts-expect-error A decoded packet isn't an unchecked `any`.
const text: string = decodePacket(packet)["raw-data"];
// @ts-expect-error A typed dictionary may also require specific keys.
encodeNamedMap({ other: 1 });
// @ts-expect-error Named dictionary keys are read-only like declared fields.
named.id = 2;
// @ts-expect-error Inline dictionaries must enforce the same required keys.
encodeMapHolder({ values: {} });
// @ts-expect-error Nullable referenced records still require their fields when present.
encodeFamily({ child: {} });
