//! Object-only union selection can borrow the generated wire keys and move the
//! matching values into one payload decoder, without a JSON object allocation.

use std::collections::{BTreeMap, BTreeSet};

use sigil_stitch::code_node::CodeNode;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::{CodeBlock, TypeName, sigil_quote};

use crate::generators::union_match::{JsonShape, UnionMemberMatch};
use crate::generators::union_wire::{TagDomain, TagOwner, UnionWirePlan};
use crate::ir::types::{IrJsonKind, IrSchemaKind, IrSpec, IrTypeExpr, IrWireShape};

use super::super::matching::MatchPlan;
use super::super::record_shape::PropertyKind;
use super::ModelSerdeContext;
use super::flat_plan::FlatRecordPlan;
use super::record_codec::FieldBinding;

// Limit both the generated stack frame and linear identifier search. Larger
// schemas keep the general matcher, as do recursive or open record shapes.
const MAX_KEYS: usize = 16;

pub(in super::super) struct Keys<'a>(Vec<&'a str>);

impl<'a> Keys<'a> {
    pub(in super::super) fn bounded(names: BTreeSet<&'a str>) -> Option<Self> {
        (1..=MAX_KEYS)
            .contains(&names.len())
            .then(|| Self(names.into_iter().collect()))
    }

    pub(in super::super) fn for_members(
        members: &'a [UnionMemberMatch],
        ir: &'a IrSpec,
    ) -> Option<Self> {
        let mut names = BTreeSet::new();
        for member in members {
            let (JsonShape::Object(properties), IrTypeExpr::Named(name)) =
                (&member.shape, &member.type_expr)
            else {
                return None;
            };
            let IrSchemaKind::Object(object) = &ir.schemas.get(name)?.kind else {
                return None;
            };
            if object.additional_properties.is_some()
                || member.fallback
                || MatchPlan::recursive(&member.shape)
            {
                return None;
            }
            names.extend(object.properties.keys().map(String::as_str));
            names.extend(properties.iter().map(|p| p.wire_name.as_str()));
        }
        Self::bounded(names)
    }

    pub(in super::super) fn len(&self) -> usize {
        self.0.len()
    }

    fn index(&self, key: &str) -> usize {
        self.0
            .binary_search(&key)
            .expect("union field was registered")
    }

    pub(in super::super) fn read(
        &self,
        unmatched: &str,
        fallback: CodeBlock,
    ) -> Result<CodeBlock, SigilStitchError> {
        let names = &self.0;
        // Quoted parentheses collapse their contents onto one line. Give the
        // arguments their own indented block inside the actual call instead.
        let mut arguments = sigil_quote!(RustLang {
            $>
            deserializer,
            names,
            $S(unmatched),
            $C(fallback),
            $<
        })?;
        arguments.nodes_mut().insert(0, CodeNode::Newline);
        sigil_quote!(RustLang {
            let names = &[$for(name in names; separator = ", ") { $S(*name) }];
            let fields = crate::serde_runtime::read_union_fields($C(arguments))?;
        })
    }

    pub(in super::super) fn condition(
        &self,
        member: &UnionMemberMatch,
        matching: &MatchPlan<'_>,
    ) -> Result<CodeBlock, SigilStitchError> {
        let JsonShape::Object(properties) = &member.shape else {
            unreachable!("planned object member")
        };
        let checks = properties
            .iter()
            .map(|p| {
                let index = self.index(&p.wire_name).to_string();
                let check = matching.condition(&p.shape, sigil_quote!(RustLang { _item })?)?;
                let method = if p.required {
                    "is_some_and"
                } else {
                    "is_none_or"
                };
                sigil_quote!(RustLang { fields[$L(index)].as_ref().$N(method)(|_item| $C(check)) })
            })
            .collect::<Result<Vec<_>, _>>()?;
        conjunction(checks)
    }
}

fn conjunction(checks: impl IntoIterator<Item = CodeBlock>) -> Result<CodeBlock, SigilStitchError> {
    let mut checks = checks.into_iter();
    let Some(first) = checks.next() else {
        return sigil_quote!(RustLang { true });
    };
    // At the start of a quoted line `&&` is parsed as a double borrow. Keep
    // only the infix operator literal; each predicate is a nested expression.
    sigil_quote!(RustLang {
        $C(first)
        $for(check in checks) {
            $>
            $L("&& ")$C(check)$<
        }
    })
}

/// Only exclusive tags on flat, required scalar records can bypass the
/// full wire matcher. This proof is deliberately narrower than tag identity.
pub(in super::super) struct TaggedRecord<'wire> {
    fields: BTreeMap<String, ScalarField>,
    tag: &'wire str,
    labels: Vec<&'wire str>,
}

impl<'wire> TaggedRecord<'wire> {
    pub(in super::super) fn plan(
        expr: &IrTypeExpr,
        wire: &UnionWirePlan<'_>,
        domains: &'wire [TagDomain<'_>],
        index: usize,
        owner: TagOwner,
        ctx: &ModelSerdeContext<'_>,
    ) -> Result<Option<Self>, SigilStitchError> {
        let domain = &domains[index];
        let tag = domain.field;
        let Some(labels) = &domain.values else {
            return Ok(None);
        };
        // Uniqueness must also exclude opaque alternatives. Disjointness is
        // insufficient on its own: check the other authored constraints below.
        if domain.allows_absent
            || labels.is_empty()
            || domains.iter().enumerate().any(|(i, other)| {
                i != index
                    && other
                        .values
                        .as_ref()
                        .is_none_or(|values| values.iter().any(|v| labels.contains(v)))
            })
        {
            return Ok(None);
        }
        let Some(labels) = labels
            .iter()
            .map(serde_json::Value::as_str)
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        let Some(flat) =
            FlatRecordPlan::for_expr(expr, sigil_quote!(RustLang { payload })?, None, ctx)?
        else {
            return Ok(None);
        };
        if flat.additional.is_some() || flat.fields.len() > MAX_KEYS {
            return Ok(None);
        }
        let Some(fields) = flat
            .fields
            .into_iter()
            .map(ScalarField::plan)
            .collect::<Option<BTreeMap<_, _>>>()
        else {
            return Ok(None);
        };
        let valid_owner = match owner {
            TagOwner::Payload => matches!(fields.get(tag).map(|f| f.kind), Some(Scalar::String)),
            TagOwner::Case => !fields.contains_key(tag) && fields.len() < MAX_KEYS,
            TagOwner::CaseWithPayloadProjection => false,
        };
        let record = Self {
            fields,
            tag,
            labels,
        };
        Ok((valid_owner
            && record.proves_shape(&wire.branches()[index], ctx.ir, &mut BTreeSet::new()))
        .then_some(record))
    }

    // For this exact set of keys every required property is present. Reject
    // any extra constraint we cannot prove from the field types, including
    // additionalProperties on a sibling conjunct. TagDomain checks the entire
    // conjunction at the discriminator, not just the model's enum values.
    fn proves_shape<'a>(
        &self,
        shape: &'a IrWireShape,
        ir: &'a IrSpec,
        path: &mut BTreeSet<&'a str>,
    ) -> bool {
        match shape {
            IrWireShape::Any | IrWireShape::Kind(IrJsonKind::Object) => true,
            IrWireShape::Reference(name) => {
                if !path.insert(name) {
                    return false;
                }
                let ok = ir
                    .wire_schemas
                    .get(name)
                    .is_some_and(|s| self.proves_shape(s, ir, path));
                path.remove(name.as_str());
                ok
            }
            IrWireShape::AllOf(parts) => parts.iter().all(|s| self.proves_shape(s, ir, path)),
            IrWireShape::Object(object) => {
                *object.additional_properties == IrWireShape::Any
                    && object
                        .required
                        .iter()
                        .all(|key| self.names().any(|name| name == key))
                    && object.properties.iter().all(|(key, shape)| {
                        if key == self.tag {
                            return self.accepts_labels(shape);
                        }
                        let Some(field) = self.fields.get(key) else {
                            // Absent optional property; any extra key takes the slow path.
                            return true;
                        };
                        matches!(shape, IrWireShape::Any)
                            || matches!(shape, IrWireShape::Kind(k) if *k == field.kind.json_kind())
                    })
            }
            IrWireShape::Array(_)
            | IrWireShape::Finite(_)
            | IrWireShape::Never
            | IrWireShape::Kind(_)
            | IrWireShape::OneOf(_)
            | IrWireShape::AnyOf(_) => false,
        }
    }

    fn accepts_labels(&self, shape: &IrWireShape) -> bool {
        match shape {
            IrWireShape::Any | IrWireShape::Kind(IrJsonKind::String) => true,
            IrWireShape::AllOf(parts) => parts.iter().all(|s| self.accepts_labels(s)),
            IrWireShape::Finite(values) => self
                .labels
                .iter()
                .all(|label| values.iter().any(|v| v == label)),
            IrWireShape::Reference(_)
            | IrWireShape::Object(_)
            | IrWireShape::Array(_)
            | IrWireShape::Never
            | IrWireShape::Kind(_)
            | IrWireShape::OneOf(_)
            | IrWireShape::AnyOf(_) => false,
        }
    }

    pub(in super::super) fn names(&self) -> impl Iterator<Item = &str> {
        self.fields
            .keys()
            .map(String::as_str)
            .chain(std::iter::once(self.tag))
    }

    pub(in super::super) fn decode(
        &self,
        keys: &Keys<'_>,
        name: &str,
        ty: &TypeName,
    ) -> Result<CodeBlock, SigilStitchError> {
        let tag = keys.index(self.tag).to_string();
        let labels = &self.labels;
        let checks = keys
            .0
            .iter()
            .enumerate()
            .filter(|(_, key)| **key != self.tag)
            .map(|(i, key)| {
                let index = i.to_string();
                let Some(field) = self.fields.get(*key) else {
                    return sigil_quote!(RustLang { fields[$L(index)].is_none() });
                };
                let check = field.kind.condition()?;
                sigil_quote!(RustLang { fields[$L(index)].as_ref().is_some_and(|v| $C(check)) })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let tag_check = sigil_quote!(RustLang {
            matches!(fields[$L(tag.as_str())].as_ref().and_then(serde_json::Value::as_str), Some($for(label in labels; separator = " | ") { $S(*label) }))
        })?;
        let guard = conjunction(std::iter::once(tag_check).chain(checks))?;
        let case_tag = !self.fields.contains_key(self.tag);
        sigil_quote!(RustLang {
            if $C(guard) {
                $if(case_tag) {
                    let mut fields = fields;
                    let tag = fields[$L(tag.as_str())].take().ok_or_else(|| serde::de::Error::missing_field($S(self.tag)))?;
                    let discriminator = serde_json::from_value(tag).map_err(serde::de::Error::custom)?;
                }
                let payload: $T(ty.clone()) = crate::serde_runtime::decode_union_fields(names, fields)
                    .map_err(serde::de::Error::custom)?;
                $if(case_tag) { return Ok(Self::$N(name) { discriminator, payload }); }
                $else { return Ok(Self::$N(name)(payload)); }
            }
        })
    }

    pub(in super::super) fn encode(&self) -> Result<CodeBlock, SigilStitchError> {
        let labels = &self.labels;
        let tag = self.fields.get(self.tag);
        let mut fields = self
            .fields
            .iter()
            .map(|(key, f)| (key.as_str(), f.serialize_ref.clone()))
            .collect::<Vec<_>>();
        if tag.is_none() {
            fields.push((self.tag, sigil_quote!(RustLang { discriminator })?));
        }
        // Keep the key order of the default serde_json::Map serializer.
        fields.sort_unstable_by_key(|(key, _)| *key);
        // Binary serializers may encode a unit variant as its numeric index.
        // Preserve their original JSON-value representation.
        let guard = if let Some(tag) = tag {
            sigil_quote!(RustLang {
                serializer.is_human_readable() && matches!($C(tag.access_expr.clone()).as_str(), $for(label in labels; separator = " | ") { $S(*label) })
            })?
        } else {
            sigil_quote!(RustLang { serializer.is_human_readable() })?
        };
        sigil_quote!(RustLang {
            if $C(guard) {
                let mut map = serde::Serializer::serialize_map(serializer, Some($L(fields.len().to_string())))?;
                $for((key, value) in fields) {
                    serde::ser::SerializeMap::serialize_entry(&mut map, $S(key), $C(value))?;
                }
                return serde::ser::SerializeMap::end(map);
            }
        })
    }
}

#[derive(Clone, Copy)]
enum Scalar {
    String,
    Boolean,
    Integer,
}

impl Scalar {
    fn condition(self) -> Result<CodeBlock, SigilStitchError> {
        match self {
            Self::String => sigil_quote!(RustLang { v.is_string() }),
            Self::Integer => sigil_quote!(RustLang { v.is_i64() || v.is_u64() }),
            Self::Boolean => sigil_quote!(RustLang { v.is_boolean() }),
        }
    }

    fn json_kind(self) -> IrJsonKind {
        match self {
            Self::String => IrJsonKind::String,
            Self::Boolean => IrJsonKind::Boolean,
            Self::Integer => IrJsonKind::Integer,
        }
    }
}

struct ScalarField {
    kind: Scalar,
    serialize_ref: CodeBlock,
    access_expr: CodeBlock,
}

impl ScalarField {
    fn plan(binding: FieldBinding) -> Option<(String, Self)> {
        if binding.kind != PropertyKind::Required {
            return None;
        }
        let ty = &binding.field_type;
        let kind = if ty == &TypeName::primitive("String") {
            Scalar::String
        } else if ty == &TypeName::primitive("bool") {
            Scalar::Boolean
        } else if ["i32", "i64", "u32", "u64"]
            .iter()
            .any(|name| ty == &TypeName::primitive(name))
        {
            Scalar::Integer
        } else {
            return None;
        };
        Some((
            binding.wire,
            Self {
                kind,
                serialize_ref: binding.serialize_ref,
                access_expr: binding.access_expr,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_stitch::{assert_rendered, lang::rust::Rust};

    #[test]
    fn field_reader_and_predicate_continuations_are_indented_once() {
        let keys = Keys(vec!["a", "b", "c"]);
        let read = keys
            .read("no match", sigil_quote!(RustLang { None }).unwrap())
            .unwrap();
        let condition = conjunction([
            sigil_quote!(RustLang { fields[0].is_some() }).unwrap(),
            sigil_quote!(RustLang { fields[1].is_none() }).unwrap(),
            sigil_quote!(RustLang { fields[2].is_some() }).unwrap(),
        ])
        .unwrap();
        let body = sigil_quote!(RustLang {
            $C(read)
            if selected.is_none() && $C(condition) {
                selected = Some(0);
            }
        })
        .unwrap();
        assert_rendered!(
            Rust::new(),
            width = 100,
            body,
            r#"let names = &["a", "b", "c"];
let fields = crate::serde_runtime::read_union_fields(
    deserializer,
    names,
    "no match",
    None,
)?;
if selected.is_none() && fields[0].is_some()
    && fields[1].is_none()
    && fields[2].is_some() {
    selected = Some(0);
}
"#
        );
    }

    #[test]
    fn case_owned_enum_tag_is_removed_before_payload_replay_and_written_once() {
        let field = ScalarField {
            kind: Scalar::Boolean,
            serialize_ref: sigil_quote!(RustLang { &payload.enabled }).unwrap(),
            access_expr: sigil_quote!(RustLang { payload.enabled }).unwrap(),
        };
        let record = TaggedRecord {
            fields: BTreeMap::from([("enabled".into(), field)]),
            tag: "kind",
            labels: vec!["flag", "toggle"],
        };
        let keys = Keys::bounded(record.names().collect()).unwrap();
        let decode = record
            .decode(&keys, "Flag", &TypeName::qualified("super", "Flag"))
            .unwrap();
        assert_rendered!(
            Rust::new(),
            width = 100,
            decode,
            r#"if matches!(fields[1].as_ref().and_then(serde_json::Value::as_str), Some("flag" | "toggle"))
    && fields[0].as_ref().is_some_and(| v | v.is_boolean()) {
    let mut fields = fields;
    let tag = fields[1].take().ok_or_else(|| serde::de::Error::missing_field("kind"))?;
    let discriminator = serde_json::from_value(tag).map_err(serde::de::Error::custom)?;
    let payload: super::Flag = crate::serde_runtime::decode_union_fields(names, fields).map_err(serde::de::Error::custom)?;
    return Ok(Self::Flag{discriminator, payload});
}
"#
        );
        let encode = record.encode().unwrap();
        assert_rendered!(
            Rust::new(),
            width = 100,
            encode,
            r#"if serializer.is_human_readable() {
    let mut map = serde::Serializer::serialize_map(serializer, Some(2))?;
    serde::ser::SerializeMap::serialize_entry(&mut map, "enabled", &payload.enabled)?;
    serde::ser::SerializeMap::serialize_entry(&mut map, "kind", discriminator)?;
    return serde::ser::SerializeMap::end(map);
}
"#
        );
    }
}
