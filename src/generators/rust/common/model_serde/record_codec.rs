//! Fixed-length single-pass `Serialize` and single-pass `MapAccess`/`SeqAccess`
//! `Deserialize` code builders shared across `additionalProperties` structs,
//! disjoint `allOf` intersections, and internally/adjacently tagged enum variants.

use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::rust::Rust;
use sigil_stitch::prelude::{TypeName, sigil_quote};
use sigil_stitch::spec::{
    fun_spec::FunSpec, modifiers::DeclarationContext, parameter_spec::ParameterSpec,
    where_spec::GenericParamSpec,
};

use crate::generators::type_application;

/// Presence and serialization/deserialization semantics of one declared field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldMode {
    /// Required field (`T`, required nullable `Option<T>`, or required nullable alias).
    /// Always serialized; missing key errors with `missing_field`.
    Required,
    /// Required raw value wrapped in `Option<InnerTy>`.
    /// Always serialized; decodes `InnerTy` and wraps in `Some(...)`.
    RequiredWrapped,
    /// Optional `Option<InnerTy>` collapsing absent and `null` to `None`.
    /// Omitted when `None`; decodes `Option<InnerTy>` and flattens.
    OptionalCollapse,
    /// Optional `Option<InnerTy>` preserving absence vs explicit `null`
    /// (`Option<Option<T>>`, optional nullable alias, or optional raw).
    /// Omitted when `None`; decodes `InnerTy` directly into `Option<InnerTy>`.
    OptionalPresence,
}

impl FieldMode {
    pub(super) fn is_always_serialized(self) -> bool {
        matches!(self, Self::Required | Self::RequiredWrapped)
    }
}

/// One declared field participating in a flat single-pass map codec.
pub(super) struct FieldBinding {
    /// Wire key name (exact JSON / MessagePack map key).
    pub(super) wire: String,
    /// Full Rust field type (e.g. `String`, `Option<String>`, `Option<Option<String>>`).
    pub(super) field_type: TypeName,
    /// Type passed to `next_value` / `BufDeserializer` for `RequiredWrapped` and
    /// `OptionalPresence` (the type inside the outer `Option<...>`).
    pub(super) decode_type: TypeName,
    /// Presence semantics.
    pub(super) mode: FieldMode,
    /// Expression yielding a shared reference to the field value during `Serialize`.
    pub(super) serialize_ref: CodeBlock,
    /// Expression on which `.is_some()` can be called directly (without extra `&` / parens).
    pub(super) access_expr: CodeBlock,
    /// Unique local slot variable name during `Deserialize` (e.g. `"__f0"`).
    pub(super) slot: String,
}

/// Optional `additionalProperties` map participating in a flat single-pass codec.
pub(super) struct AdditionalBinding {
    /// Value type `V` of `HashMap<String, V>`.
    pub(super) value_type: TypeName,
    /// Expression yielding `&HashMap<String, V>` during `Serialize`.
    pub(super) serialize_ref: CodeBlock,
    /// Expression on which `.len()` can be called directly (without extra `&` / parens).
    pub(super) access_expr: CodeBlock,
    /// Unique local variable name during `Deserialize`.
    pub(super) slot: String,
}

/// Build a structured `serde::Serialize::serialize` or `serde::Deserialize::deserialize`
/// method signature wrapping `body`.
pub(super) fn serde_method(
    method: &str,
    param: &str,
    bound: &str,
    argument: &str,
    serialize_result: Option<TypeName>,
    body: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let trait_type = TypeName::qualified("serde", bound);
    let trait_type = if serialize_result.is_some() {
        trait_type
    } else {
        // sigil-stitch TypeArgument cannot represent a lifetime separately.
        type_application(trait_type, vec![TypeName::raw("'de")])
    };
    let mut function = FunSpec::builder(method)
        .add_generic_param(GenericParamSpec::single(param)?.with_bound(trait_type)?);
    if serialize_result.is_some() {
        function = function.add_param(ParameterSpec::of("&self", TypeName::primitive("")));
    }
    function
        .add_param(ParameterSpec::of(argument, TypeName::primitive(param)))
        .returns(vec![type_application(
            TypeName::qualified("std::result", "Result"),
            vec![
                serialize_result.unwrap_or_else(|| TypeName::primitive("Self")),
                TypeName::qualified(param, "Error"),
            ],
        )])
        .body(body)
        .build()?
        .emit(&Rust::new(), DeclarationContext::Member)
}

/// Emit fixed-length single-pass `serialize_struct` (when all keys are static)
/// or `serialize_map(Some(__len))` (when `additional` carries dynamic keys).
///
/// Any `additionalProperties` key collision with declared keys or the internal
/// tag is rejected before opening the map so streaming writers never emit
/// partial output on error.
pub(super) fn emit_serialize_map_body(
    struct_name: &str,
    fields: &[FieldBinding],
    additional: Option<&AdditionalBinding>,
    internal_tag: Option<(&str, &str)>,
    serializer_ident: &str,
) -> Result<CodeBlock, SigilStitchError> {
    let always_count = usize::from(internal_tag.is_some())
        + fields
            .iter()
            .filter(|f| f.mode.is_always_serialized())
            .count();
    let optional_accesses: Vec<&CodeBlock> = fields
        .iter()
        .filter(|f| !f.mode.is_always_serialized())
        .map(|f| &f.access_expr)
        .collect();
    let has_optional = !optional_accesses.is_empty();
    let base_len = format!("{always_count}usize");

    let len_decl = if let Some(add) = additional {
        let add_access = &add.access_expr;
        sigil_quote!(RustLang {
            $if(has_optional) {
                let mut __len: usize = $L(base_len.as_str()) + $C(add_access.clone()).len();
            } $else {
                let __len: usize = $L(base_len.as_str()) + $C(add_access.clone()).len();
            }
            $for(opt_access in &optional_accesses) {
                if $C((*opt_access).clone()).is_some() {
                    __len += 1;
                }
            }
        })?
    } else {
        sigil_quote!(RustLang {
            $if(has_optional) {
                let mut __len: usize = $L(base_len.as_str());
            } $else {
                let __len: usize = $L(base_len.as_str());
            }
            $for(opt_access in &optional_accesses) {
                if $C((*opt_access).clone()).is_some() {
                    __len += 1;
                }
            }
        })?
    };

    if let Some(add) = additional {
        let mut forbidden: Vec<&str> =
            Vec::with_capacity(usize::from(internal_tag.is_some()) + fields.len());
        if let Some((tag_wire, _)) = internal_tag {
            forbidden.push(tag_wire);
        }
        for f in fields {
            forbidden.push(f.wire.as_str());
        }
        let add_access = &add.access_expr;
        let collision_guard = match forbidden.as_slice() {
            [] => None,
            [single] => {
                let msg = format!("duplicate field `{single}`");
                let non_empty = sigil_quote!(RustLang { !$C(add_access.clone()).is_empty() })?;
                Some(sigil_quote!(RustLang {
                    if $C(non_empty) {
                        for __k in $C(add_access.clone()).keys() {
                            if __k.as_str() == $S(*single) {
                                return std::result::Result::Err(serde::ser::Error::custom($S(&msg)));
                            }
                        }
                    }
                })?)
            }
            many => {
                let arms: Vec<CodeBlock> = many
                    .iter()
                    .map(|key| {
                        let msg = format!("duplicate field `{key}`");
                        sigil_quote!(RustLang {
                            $S(*key) => return std::result::Result::Err(serde::ser::Error::custom($S(&msg))),
                        })
                    })
                    .collect::<Result<_, _>>()?;
                let non_empty = sigil_quote!(RustLang { !$C(add_access.clone()).is_empty() })?;
                Some(sigil_quote!(RustLang {
                    if $C(non_empty) {
                        for __k in $C(add_access.clone()).keys() {
                            match __k.as_str() {
                                $C_each(arms)
                                _ => {}
                            }
                        }
                    }
                })?)
            }
        };

        let tag_entry = internal_tag
            .map(|(wire, val)| {
                sigil_quote!(RustLang {
                    serde::ser::SerializeMap::serialize_entry(&mut __map, $S(wire), $S(val))?;
                })
            })
            .transpose()?;

        let field_entries: Vec<CodeBlock> = fields
            .iter()
            .map(|f| {
                let wire = f.wire.as_str();
                let val_ref = &f.serialize_ref;
                if f.mode.is_always_serialized() {
                    sigil_quote!(RustLang {
                        serde::ser::SerializeMap::serialize_entry(&mut __map, $S(wire), $C(val_ref.clone()))?;
                    })
                } else {
                    sigil_quote!(RustLang {
                        if let std::option::Option::Some(__v) = $C(val_ref.clone()) {
                            serde::ser::SerializeMap::serialize_entry(&mut __map, $S(wire), __v)?;
                        }
                    })
                }
            })
            .collect::<Result<_, _>>()?;

        let add_ref = &add.serialize_ref;
        return sigil_quote!(RustLang {
            $if(collision_guard.is_some()) {
                $C(collision_guard.unwrap())
            }
            $C(len_decl)
            let mut __map = serde::Serializer::serialize_map($N(serializer_ident), std::option::Option::Some(__len))?;
            $if(tag_entry.is_some()) {
                $C(tag_entry.unwrap())
            }
            $C_each(field_entries)
            for (__k, __v) in $C(add_ref.clone()) {
                serde::ser::SerializeMap::serialize_entry(&mut __map, __k, __v)?;
            }
            serde::ser::SerializeMap::end(__map)
        });
    }

    let tag_entry = internal_tag
        .map(|(wire, val)| {
            sigil_quote!(RustLang {
                serde::ser::SerializeStruct::serialize_field(&mut __state, $S(wire), $S(val))?;
            })
        })
        .transpose()?;

    let field_entries: Vec<CodeBlock> = fields
        .iter()
        .map(|f| {
            let wire = f.wire.as_str();
            let val_ref = &f.serialize_ref;
            if f.mode.is_always_serialized() {
                sigil_quote!(RustLang {
                    serde::ser::SerializeStruct::serialize_field(&mut __state, $S(wire), $C(val_ref.clone()))?;
                })
            } else {
                sigil_quote!(RustLang {
                    if let std::option::Option::Some(__v) = $C(val_ref.clone()) {
                        serde::ser::SerializeStruct::serialize_field(&mut __state, $S(wire), __v)?;
                    }
                })
            }
        })
        .collect::<Result<_, _>>()?;

    sigil_quote!(RustLang {
        $C(len_decl)
        let mut __state = serde::Serializer::serialize_struct($N(serializer_ident), $S(struct_name), __len)?;
        $if(tag_entry.is_some()) {
            $C(tag_entry.unwrap())
        }
        $C_each(field_entries)
        serde::ser::SerializeStruct::end(__state)
    })
}

/// Emit single-pass `SeqAccess` body for fixed-field structs (without
/// `additionalProperties`), enabling compact positional formats such as
/// `rmp_serde::to_vec` and `postcard`.
pub(super) fn emit_deserialize_seq_body(
    fields: &[FieldBinding],
    construct: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let field_reads: Vec<CodeBlock> = fields
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            let idx_lit = format!("{idx}usize");
            match f.mode {
                FieldMode::Required => sigil_quote!(RustLang {
                    let $N(&f.slot): $T(f.field_type.clone()) =
                        serde::de::SeqAccess::next_element(&mut __seq)?
                            .ok_or_else(|| serde::de::Error::invalid_length($L(idx_lit.as_str()), &self))?;
                }),
                FieldMode::RequiredWrapped => sigil_quote!(RustLang {
                    let $N(&f.slot): $T(f.field_type.clone()) = std::option::Option::Some(
                        serde::de::SeqAccess::next_element::<$T(f.decode_type.clone())>(&mut __seq)?
                            .ok_or_else(|| serde::de::Error::invalid_length($L(idx_lit.as_str()), &self))?,
                    );
                }),
                FieldMode::OptionalCollapse => sigil_quote!(RustLang {
                    let $N(&f.slot): $T(f.field_type.clone()) =
                        serde::de::SeqAccess::next_element::<$T(f.field_type.clone())>(&mut __seq)?
                            .flatten();
                }),
                FieldMode::OptionalPresence => sigil_quote!(RustLang {
                    let $N(&f.slot): $T(f.field_type.clone()) =
                        serde::de::SeqAccess::next_element::<$T(f.decode_type.clone())>(&mut __seq)?;
                }),
            }
        })
        .collect::<Result<_, _>>()?;

    sigil_quote!(RustLang {
        $C_each(field_reads)
        std::result::Result::Ok($C(construct))
    })
}

/// Emit single-pass `MapAccess` body that reads `mut __map: A` and returns `Ok(construct)`.
pub(super) fn emit_deserialize_map_body(
    fields: &[FieldBinding],
    additional: Option<&AdditionalBinding>,
    duplicate_tag: Option<&str>,
    construct: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    if fields.is_empty() && additional.is_none() {
        return if let Some(tag) = duplicate_tag {
            sigil_quote!(RustLang {
                crate::serde_runtime::drain_unit_map(&mut __map, $S(tag))?;
                std::result::Result::Ok($C(construct))
            })
        } else {
            sigil_quote!(RustLang {
                while let std::option::Option::Some((_, _)) = serde::de::MapAccess::next_entry::<
                    serde::de::IgnoredAny,
                    serde::de::IgnoredAny,
                >(&mut __map)? {}
                std::result::Result::Ok($C(construct))
            })
        };
    }

    if fields.is_empty()
        && duplicate_tag.is_none()
        && let Some(add) = additional
    {
        let map_ty = type_application(
            TypeName::qualified("std::collections", "HashMap"),
            vec![TypeName::primitive("String"), add.value_type.clone()],
        );
        return sigil_quote!(RustLang {
            let mut $N(&add.slot): $T(map_ty) = std::collections::HashMap::with_capacity(
                serde::de::MapAccess::size_hint(&__map).unwrap_or(0).min(4096usize),
            );
            while let std::option::Option::Some((__k, __v)) = serde::de::MapAccess::next_entry(&mut __map)? {
                $N(&add.slot).insert(__k, __v);
            }
            std::result::Result::Ok($C(construct))
        });
    }

    let field_variants: Vec<String> = (0..fields.len()).map(|i| format!("F{i}")).collect();
    let has_additional = additional.is_some();
    let has_dup_tag = duplicate_tag.is_some();
    let has_any_named_key = !fields.is_empty() || has_dup_tag;

    let str_arms: Vec<CodeBlock> = fields
        .iter()
        .zip(&field_variants)
        .map(|(f, variant)| {
            sigil_quote!(RustLang {
                $S(&f.wire) => std::result::Result::Ok(__Field::$N(variant)),
            })
        })
        .collect::<Result<_, _>>()?;

    let dup_tag_str_arm = duplicate_tag
        .map(|tag| {
            sigil_quote!(RustLang {
                $S(tag) => std::result::Result::Ok(__Field::Tag),
            })
        })
        .transpose()?;

    let (visit_str_body, visit_string_method) = if has_additional {
        let str_body = if has_any_named_key {
            sigil_quote!(RustLang {
                match v {
                    $C_each(str_arms.clone())
                    $if(dup_tag_str_arm.is_some()) {
                        $C(dup_tag_str_arm.clone().unwrap())
                    }
                    _ => std::result::Result::Ok(__Field::Other(v.to_owned())),
                }
            })?
        } else {
            sigil_quote!(RustLang {
                std::result::Result::Ok(__Field::Other(v.to_owned()))
            })?
        };
        let string_body = if has_any_named_key {
            sigil_quote!(RustLang {
                match v.as_str() {
                    $C_each(str_arms)
                    $if(dup_tag_str_arm.is_some()) {
                        $C(dup_tag_str_arm.unwrap())
                    }
                    _ => std::result::Result::Ok(__Field::Other(v)),
                }
            })?
        } else {
            sigil_quote!(RustLang {
                std::result::Result::Ok(__Field::Other(v))
            })?
        };
        let string_method = sigil_quote!(RustLang {
            #[inline]
            fn visit_string<E: serde::de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                $C(string_body)
            }
        })?;
        (str_body, Some(string_method))
    } else {
        let str_body = sigil_quote!(RustLang {
            match v {
                $C_each(str_arms)
                $if(dup_tag_str_arm.is_some()) {
                    $C(dup_tag_str_arm.unwrap())
                }
                _ => std::result::Result::Ok(__Field::Ignore),
            }
        })?;
        (str_body, None)
    };

    let visit_bytes_body = if has_additional {
        sigil_quote!(RustLang {
            match std::str::from_utf8(v) {
                std::result::Result::Ok(s) => self.visit_str(s),
                std::result::Result::Err(_) => std::result::Result::Err(serde::de::Error::invalid_value(
                    serde::de::Unexpected::Bytes(v),
                    &self,
                )),
            }
        })?
    } else {
        sigil_quote!(RustLang {
            match std::str::from_utf8(v) {
                std::result::Result::Ok(s) => self.visit_str(s),
                std::result::Result::Err(_) => std::result::Result::Ok(__Field::Ignore),
            }
        })?
    };

    let field_enum_def = sigil_quote!(RustLang {
        enum __Field {
            $for(variant in &field_variants) {
                $N(variant),
            }
            $if(has_dup_tag) {
                Tag,
            }
            $if(has_additional) {
                Other(String),
            } $else {
                Ignore,
            }
        }

        impl<'de> serde::Deserialize<'de> for __Field {
            #[inline]
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                struct __FieldVisitor;

                impl<'de> serde::de::Visitor<'de> for __FieldVisitor {
                    type Value = __Field;

                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("field identifier")
                    }

                    #[inline]
                    fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                        $C(visit_str_body)
                    }

                    $if(visit_string_method.is_some()) {
                        $C(visit_string_method.unwrap())
                    }

                    #[inline]
                    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> std::result::Result<Self::Value, E> {
                        $C(visit_bytes_body)
                    }
                }

                serde::Deserializer::deserialize_identifier(deserializer, __FieldVisitor)
            }
        }
    })?;

    let slot_decls: Vec<CodeBlock> = fields
        .iter()
        .map(|f| {
            let slot_ty = match f.mode {
                FieldMode::Required | FieldMode::OptionalCollapse => {
                    TypeName::optional(f.field_type.clone())
                }
                FieldMode::RequiredWrapped => TypeName::optional(f.decode_type.clone()),
                FieldMode::OptionalPresence => f.field_type.clone(),
            };
            sigil_quote!(RustLang {
                let mut $N(&f.slot): $T(slot_ty) = std::option::Option::None;
            })
        })
        .collect::<Result<_, _>>()?;

    let additional_decl = additional
        .map(|add| {
            let declared_count = format!("{}usize", fields.len());
            let cap = if fields.is_empty() {
                sigil_quote!(RustLang {
                    serde::de::MapAccess::size_hint(&__map).unwrap_or(0).min(4096usize)
                })?
            } else {
                sigil_quote!(RustLang {
                    serde::de::MapAccess::size_hint(&__map)
                        .unwrap_or(0)
                        .saturating_sub($L(declared_count.as_str()))
                        .min(4096usize)
                })?
            };
            let map_ty = type_application(
                TypeName::qualified("std::collections", "HashMap"),
                vec![TypeName::primitive("String"), add.value_type.clone()],
            );
            sigil_quote!(RustLang {
                let mut $N(&add.slot): $T(map_ty) = std::collections::HashMap::with_capacity($C(cap));
            })
        })
        .transpose()?;

    let map_arms: Vec<CodeBlock> = fields
        .iter()
        .zip(&field_variants)
        .map(|(f, variant)| {
            sigil_quote!(RustLang {
                __Field::$N(variant) => {
                    if $N(&f.slot).is_some() {
                        return std::result::Result::Err(serde::de::Error::duplicate_field($S(&f.wire)));
                    }
                    $N(&f.slot) = std::option::Option::Some(serde::de::MapAccess::next_value(&mut __map)?);
                }
            })
        })
        .collect::<Result<_, _>>()?;

    let dup_tag_arm = duplicate_tag
        .map(|tag| {
            sigil_quote!(RustLang {
                __Field::Tag => {
                    return std::result::Result::Err(serde::de::Error::duplicate_field($S(tag)));
                }
            })
        })
        .transpose()?;

    let trailing_arm = if let Some(add) = additional {
        sigil_quote!(RustLang {
            __Field::Other(__k) => {
                $N(&add.slot).insert(__k, serde::de::MapAccess::next_value(&mut __map)?);
            }
        })?
    } else {
        sigil_quote!(RustLang {
            __Field::Ignore => {
                let _ = serde::de::MapAccess::next_value::<serde::de::IgnoredAny>(&mut __map)?;
            }
        })?
    };

    let finalize_stmts: Vec<CodeBlock> = fields
        .iter()
        .filter_map(|f| match f.mode {
            FieldMode::Required => Some(sigil_quote!(RustLang {
                let $N(&f.slot) = $N(&f.slot).ok_or_else(|| serde::de::Error::missing_field($S(&f.wire)))?;
            })),
            FieldMode::RequiredWrapped => Some(sigil_quote!(RustLang {
                let $N(&f.slot) = std::option::Option::Some(
                    $N(&f.slot).ok_or_else(|| serde::de::Error::missing_field($S(&f.wire)))?,
                );
            })),
            FieldMode::OptionalCollapse => Some(sigil_quote!(RustLang {
                let $N(&f.slot) = $N(&f.slot).flatten();
            })),
            FieldMode::OptionalPresence => None,
        })
        .collect::<Result<_, _>>()?;

    sigil_quote!(RustLang {
        $C(field_enum_def)
        $C_each(slot_decls)
        $if(additional_decl.is_some()) {
            $C(additional_decl.unwrap())
        }
        while let std::option::Option::Some(__field) = serde::de::MapAccess::next_key::<__Field>(&mut __map)? {
            match __field {
                $C_each(map_arms)
                $if(dup_tag_arm.is_some()) {
                    $C(dup_tag_arm.unwrap())
                }
                $C(trailing_arm)
            }
        }
        $C_each(finalize_stmts)
        std::result::Result::Ok($C(construct))
    })
}
