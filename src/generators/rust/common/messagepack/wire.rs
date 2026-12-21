//! Emits single-pass zero-copy MessagePack wire encoders, decoders, and public
//! export functions for `src/messagepack.rs`.

use heck::{ToPascalCase, ToSnakeCase};
use sigil_stitch::code_block::CodeBlock;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::prelude::sigil_quote;
use sigil_stitch::spec::annotation_spec::AnnotationSpec;
use sigil_stitch::spec::file_spec::FileSpec;
use sigil_stitch::spec::fun_spec::FunSpec;
use sigil_stitch::spec::import_spec::ImportSpec;
use sigil_stitch::spec::modifiers::Visibility;
use sigil_stitch::spec::parameter_spec::ParameterSpec;
use sigil_stitch::type_name::TypeName;

use super::result;
use crate::codegen::traits::file_writer::FileInfo;
use crate::config::UnknownFieldsPolicy;
use crate::generators::messagepack::{Field, Plan, Record, Shape, TaggedCase, Value};
use crate::generators::rust::common::config::{RustGeneratorConfig, RustMapType};
use crate::generators::rust::common::emit_models::{
    AliasRepresentation, alias_representation, integer_enum_variant, string_enum_variants,
    tagged_case_field_names, tagged_union_variants,
};
use crate::generators::rust::common::transport::{AdapterNames, TransportPlan, schema_model_type};
use crate::generators::rust::common::{field_names::FieldNames, project_files::with_header};
use crate::generators::{ArtifactKind, GeneratorError, type_application};
use crate::ir::types::{IrSchemaKind, IrSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WireDirection {
    Encode,
    Decode,
}

#[derive(Clone, Copy)]
pub(super) enum WireScope<'a> {
    Local(&'a AdapterNames),
    Qualified(&'a AdapterNames),
}

impl WireScope<'_> {
    fn adapter(self, name: &str, direction: WireDirection) -> Result<CodeBlock, SigilStitchError> {
        let (Self::Local(names) | Self::Qualified(names)) = self;
        let method = match direction {
            WireDirection::Encode => names.encoder(name),
            WireDirection::Decode => names.decoder(name),
        };
        match self {
            Self::Local(_) => sigil_quote!(Rust { $N(method) }),
            Self::Qualified(_) => sigil_quote!(Rust { crate::messagepack::$N(method) }),
        }
    }
}

pub(in crate::generators::rust) fn emit_files(
    plan: &TransportPlan<'_>,
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    header: &str,
    map_type: RustMapType,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let render = || -> Result<String, SigilStitchError> {
        let mut file = FileSpec::builder("messagepack.rs");
        // Scalar-only transports call the runtime directly, without named adapters.
        if !plan.schema_plan().shapes().is_empty() {
            file = file.add_import(ImportSpec::named("crate::error", "Error"));
        }
        if plan.has_response_format_choice() {
            file = file.add_code(sigil_quote!(Rust {
                pub use crate::messagepack_runtime::ResponseFormat;
            })?);
        }
        for (name, shape) in plan.schema_plan().shapes() {
            let model = schema_model_type(ir, config, name);
            if plan.is_export_root(name) {
                for adapter in public_exports(name, &model, &plan.adapters)? {
                    file = file.add_function(adapter);
                }
            }
            for adapter in streaming_adapters(ir, config, plan, name, &model, shape)? {
                file = file.add_function(adapter);
            }
        }
        file.build()?.render(100)
    };
    let body = render().map_err(|source| {
        GeneratorError::emission(ArtifactKind::Runtime, "MessagePack exports", source)
    })?;
    // Use the crate layout's effective map type: a scalar-only codec must not
    // refer to indexmap when no generated dictionary needs the dependency.
    let entries = match map_type {
        RustMapType::HashMap => include_str!("../runtime/messagepack_hashmap.rs.txt"),
        RustMapType::IndexMap | RustMapType::BTreeMap => {
            include_str!("../runtime/messagepack_ordered.rs.txt")
        }
    };
    let runtime = [
        header,
        include_str!("../runtime/messagepack.rs.txt"),
        "\n",
        map_type.dictionary_runtime(),
        "\n",
        entries,
    ]
    .concat();
    Ok(vec![
        FileInfo::project("src/messagepack.rs".into(), with_header(header, &body)),
        FileInfo::project("src/messagepack_runtime.rs".into(), runtime),
    ])
}

fn writer_param() -> ParameterSpec {
    ParameterSpec::of(
        "writer",
        TypeName::reference_mut(TypeName::qualified("crate::messagepack_runtime", "Writer")),
    )
}

fn reader_param() -> ParameterSpec {
    ParameterSpec::of(
        "reader",
        TypeName::reference_mut(type_application(
            TypeName::qualified("crate::messagepack_runtime", "Reader"),
            vec![TypeName::primitive("'_")],
        )),
    )
}

fn streaming_adapters(
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    plan: &TransportPlan<'_>,
    name: &str,
    model: &TypeName,
    shape: &Shape<'_>,
) -> Result<[FunSpec; 2], SigilStitchError> {
    let (encode_body, decode_body) = match shape {
        Shape::Alias(alias) => alias_adapters(
            ir,
            config,
            name,
            model,
            alias,
            WireScope::Local(&plan.adapters),
        )?,
        Shape::Record(record) => record_adapters(plan, model, record)?,
        Shape::StringEnum(values) => string_enum_adapters(model, values)?,
        Shape::IntegerEnum(values) => integer_enum_adapters(model, values)?,
        Shape::Tagged { field, cases } => {
            let IrSchemaKind::TaggedUnion(union) = &ir.schemas[name].kind else {
                unreachable!("tagged shapes are planned from tagged unions");
            };
            tagged_adapters(ir, plan, model, field, cases, &tagged_union_variants(union))?
        }
    };
    let allow_dead_code = AnnotationSpec::new("allow").arg("dead_code");
    let encode = FunSpec::builder(&plan.adapters.encoder(name))
        .annotate(allow_dead_code.clone())
        .visibility(Visibility::PublicCrate)
        .add_param(writer_param())
        .add_param(ParameterSpec::of(
            "value",
            TypeName::reference(model.clone()),
        ))
        .returns(vec![result(TypeName::primitive("()"))])
        .body(encode_body)
        .build()?;
    let decode = FunSpec::builder(&plan.adapters.decoder(name))
        .annotate(allow_dead_code)
        .visibility(Visibility::PublicCrate)
        .add_param(reader_param())
        .returns(vec![result(model.clone())])
        .body(decode_body)
        .build()?;
    Ok([encode, decode])
}

fn alias_adapters(
    ir: &IrSpec,
    config: &RustGeneratorConfig,
    name: &str,
    model: &TypeName,
    alias: &Value<'_>,
    scope: WireScope<'_>,
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let schema = &ir.schemas[name];
    let IrSchemaKind::Alias(expr) = &schema.kind else {
        unreachable!("alias shapes are planned from alias schemas");
    };
    match alias_representation(schema, expr, config) {
        AliasRepresentation::Newtype => {
            let decode_inner = decode_expr(alias, "reader", scope)?;
            Ok((
                encode_expr(alias, "writer", sigil_quote!(Rust { &value.0 })?, scope)?,
                sigil_quote!(Rust {
                    $C(decode_inner).map($T(model.clone()))
                })?,
            ))
        }
        AliasRepresentation::TypeAlias | AliasRepresentation::Suppressed => Ok((
            encode_expr(alias, "writer", sigil_quote!(Rust { value })?, scope)?,
            decode_expr(alias, "reader", scope)?,
        )),
    }
}

fn record_adapters(
    plan: &TransportPlan<'_>,
    model: &TypeName,
    record: &Record<'_>,
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let mut names = FieldNames::for_record(record.additional.is_some());
    let fields = record
        .fields
        .iter()
        .map(|field| WireField::new(plan.schema_plan(), field, names.allocate(field.wire)))
        .collect::<Vec<_>>();
    let scope = WireScope::Local(&plan.adapters);
    let encode = encode_record(&fields, record, scope)?;
    let decode = decode_record(plan.unknown_fields(), model, &fields, record, scope)?;
    Ok((encode, decode))
}

fn encode_record(
    fields: &[WireField<'_>],
    record: &Record<'_>,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let additional = record.additional.as_ref();
    let EncodeFieldParts {
        optional_increments,
        writes,
    } = encode_fields(fields, None, scope)?;
    let required_count = fields.len() - optional_increments.len();
    let keys: Vec<&str> = fields.iter().map(|field| field.wire).collect();
    let has_additional = additional.is_some();
    let additional_write: Vec<CodeBlock> = additional
        .map(|value| {
            let item_fn = adapt_fn(value, WireDirection::Encode, scope)?;
            sigil_quote!(Rust {
                writer.write_additional_entries(&value.additional_properties, $C(item_fn))?;
            })
        })
        .transpose()?
        .into_iter()
        .collect();
    let base_len_literal = format!("{required_count}usize");
    let len_expr = if has_additional {
        sigil_quote!(Rust { $L(base_len_literal.as_str()) + value.additional_properties.len() })?
    } else {
        sigil_quote!(Rust { $L(base_len_literal.as_str()) })?
    };
    let has_optional = !optional_increments.is_empty();
    sigil_quote!(Rust {
        $if(fields.is_empty() && !has_additional) {
            let _ = value;
            writer.enter_map(0)?;
            writer.leave_container();
            Ok(())
        } $else {
            $if(has_additional) {
                crate::messagepack_runtime::Writer::check_additional_keys(
                    &[$for(key in &keys; separator = ", ") { $S(*key) }],
                    &value.additional_properties,
                )?;
                $for(key in &record.required_extra) {
                    if !value.additional_properties.contains_key($S(*key)) {
                        return Err(Error::MissingField($S(*key)));
                    }
                }
            }
            $if(has_optional) {
                let mut len = $C(len_expr);
                $C_each(optional_increments)
            } $else {
                let len = $C(len_expr);
            }
            writer.enter_map(len)?;
            $C_each(writes)
            $C_each(additional_write)
            writer.leave_container();
            Ok(())
        }
    })
}

fn decode_record(
    unknown_fields: UnknownFieldsPolicy,
    model: &TypeName,
    fields: &[WireField<'_>],
    record: &Record<'_>,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let additional = record.additional.as_ref();
    let has_additional = additional.is_some();
    let reject = unknown_fields == UnknownFieldsPolicy::Reject && !has_additional;
    let track_unknown = !reject && !has_additional;
    let field_count_lit = format!("{}usize", fields.len());

    let DecodeFieldParts {
        decls,
        arms: match_arms,
        mut members,
    } = decode_field_parts(fields, scope)?;
    if has_additional {
        members.push(sigil_quote!(Rust {
            additional_properties,
        })?);
    }
    let catch_all = if let Some(extra_value) = additional {
        let item_fn = adapt_fn(extra_value, WireDirection::Decode, scope)?;
        sigil_quote!(Rust {
            key => reader.insert_entry(&mut additional_properties, key, $C(item_fn))?,
        })?
    } else if reject {
        sigil_quote!(Rust {
            key => return Err(Error::UnknownField(key.to_owned())),
        })?
    } else {
        sigil_quote!(Rust {
            key => {
                unknown.insert(key)?;
                reader.skip_value()?;
            }
        })?
    };

    let empty_closed = fields.is_empty() && !has_additional;
    sigil_quote!(Rust {
        let len = reader.enter_map()?;
        $C_each(decls)
        $if(has_additional) {
            let mut additional_properties = crate::messagepack_runtime::new_dictionary(
                len.saturating_sub($L(field_count_lit.as_str())).min(256),
            );
        }
        $if(track_unknown) {
            let mut unknown = crate::messagepack_runtime::UnknownKeySet::new();
        }
        for _ in 0..len {
            $if(empty_closed && reject) {
                let key = reader.read_key_str()?;
                return Err(Error::UnknownField(key.to_owned()));
            } $else_if(empty_closed) {
                let key = reader.read_key_str()?;
                unknown.insert(key)?;
                reader.skip_value()?;
            } $else {
                match reader.read_key_str()? {
                    $C_each(match_arms)
                    $C(catch_all)
                }
            }
        }
        reader.leave_container();
        $for(key in &record.required_extra) {
            if !additional_properties.contains_key($S(*key)) {
                return Err(Error::MissingField($S(*key)));
            }
        }
        let output = $T(model.clone()) {
            $C_each(members)
        };
        Ok(output)
    })
}

fn tagged_adapters(
    ir: &IrSpec,
    plan: &TransportPlan<'_>,
    model: &TypeName,
    field: &str,
    cases: &[TaggedCase<'_>],
    variants: &[String],
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let mut encode_arms = Vec::with_capacity(cases.len());
    let mut decode_arms = Vec::with_capacity(cases.len());
    for (case, variant) in cases.iter().zip(variants) {
        // Allocate using the case object's full property list (including the
        // internal tag) so colliding identifiers match `emit_models`.
        let symbols = tagged_case_symbols(ir, case.schema, field);
        let fields = case
            .fields
            .iter()
            .zip(symbols)
            .map(|(field, symbol)| WireField::new(plan.schema_plan(), field, symbol))
            .collect::<Vec<_>>();
        let scope = WireScope::Local(&plan.adapters);
        encode_arms.push(encode_tagged_case(
            model, field, case.tag, variant, &fields, scope,
        )?);
        decode_arms.push(decode_tagged_case(
            model,
            field,
            case.tag,
            variant,
            &fields,
            plan.unknown_fields(),
            scope,
        )?);
    }
    let encode = sigil_quote!(Rust {
        match value {
            $C_each(encode_arms)
        }
    })?;
    let decode = sigil_quote!(Rust {
        let len = reader.enter_map()?;
        let start = reader.mark();
        let tag = reader.find_tag(len, $S(field))?;
        reader.rewind(start);
        let output = match tag {
            $C_each(decode_arms)
            other => return Err(Error::UnknownVariant(other.to_owned())),
        };
        reader.leave_container();
        Ok(output)
    })?;
    Ok((encode, decode))
}

fn encode_tagged_case(
    model: &TypeName,
    field: &str,
    tag: &str,
    variant: &str,
    fields: &[WireField<'_>],
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let locals: Vec<String> = (0..fields.len())
        .map(|index| format!("field_{index}"))
        .collect();
    let unit = fields.is_empty();
    let EncodeFieldParts {
        optional_increments,
        writes,
    } = encode_fields(fields, Some(&locals), scope)?;
    let required_count = fields.len() - optional_increments.len() + 1;
    let base_len_literal = format!("{required_count}usize");
    let has_optional = !optional_increments.is_empty();
    let bindings = fields
        .iter()
        .zip(&locals)
        .map(|(field, local)| sigil_quote!(Rust { $N(&field.symbol): $N(local), }))
        .collect::<Result<Vec<_>, _>>()?;
    sigil_quote!(Rust {
        $if(unit) {
            $T(model.clone())::$N(variant) => {
                writer.enter_map(1)?;
                writer.write_string($S(field))?;
                writer.write_string($S(tag))?;
                writer.leave_container();
                Ok(())
            }
        } $else {
            $T(model.clone())::$N(variant) {
                $C_each(bindings)
            } => {
                $if(has_optional) {
                    let mut len = $L(base_len_literal.as_str());
                    $C_each(optional_increments)
                } $else {
                    let len = $L(base_len_literal.as_str());
                }
                writer.enter_map(len)?;
                writer.write_string($S(field))?;
                writer.write_string($S(tag))?;
                $C_each(writes)
                writer.leave_container();
                Ok(())
            }
        }
    })
}

fn decode_tagged_case(
    model: &TypeName,
    tag_field: &str,
    tag: &str,
    variant: &str,
    fields: &[WireField<'_>],
    unknown_fields: UnknownFieldsPolicy,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    let unit = fields.is_empty();
    let reject = unknown_fields == UnknownFieldsPolicy::Reject;
    let DecodeFieldParts {
        decls,
        arms: match_arms,
        members,
    } = decode_field_parts(fields, scope)?;
    let catch_all = if reject {
        sigil_quote!(Rust {
            key => return Err(Error::UnknownField(key.to_owned())),
        })?
    } else {
        sigil_quote!(Rust {
            key => {
                unknown.insert(key)?;
                reader.skip_value()?;
            }
        })?
    };
    sigil_quote!(Rust {
        $S(tag) => {
            let mut tag_seen = false;
            $C_each(decls)
            $if(!reject) {
                let mut unknown = crate::messagepack_runtime::UnknownKeySet::new();
            }
            for _ in 0..len {
                match reader.read_key_str()? {
                    $S(tag_field) => {
                        if tag_seen {
                            return Err(Error::DuplicateField($S(tag_field).to_owned()));
                        }
                        tag_seen = true;
                        let _ = reader.read_str_slice().map_err($L("|error|") error.at_field($S(tag_field)))?;
                    }
                    $C_each(match_arms)
                    $C(catch_all)
                }
            }
            $if(unit) {
                $T(model.clone())::$N(variant)
            } $else {
                $T(model.clone())::$N(variant) {
                    $C_each(members)
                }
            }
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldMode {
    Required,
    Optional,
    OptionalNullable,
}

/// Select the actual Rust field payload once for sizing, encoding and decoding.
struct WireField<'a> {
    wire: &'a str,
    symbol: String,
    mode: FieldMode,
    value: &'a Value<'a>,
}

impl<'a> WireField<'a> {
    fn new(plan: &'a Plan<'a>, field: &'a Field<'a>, symbol: String) -> Self {
        let mut value = &field.value;
        let mode = if field.required {
            // A nullable alias already includes the null wrapper. Preserve the
            // alias (and its newtype constructor) rather than wrapping it again.
            while let Value::Nullable(inner) = value
                && nullable_payload(plan, inner).is_some()
            {
                value = inner;
            }
            FieldMode::Required
        } else if let Some(payload) = nullable_payload(plan, value) {
            value = payload;
            while let Some(payload) = nullable_payload(plan, value) {
                value = payload;
            }
            FieldMode::OptionalNullable
        } else {
            FieldMode::Optional
        };
        Self {
            wire: field.wire,
            symbol,
            mode,
            value,
        }
    }
}

/// `Plan` rejects recursive references before emission. Follow only outer aliases,
/// keeping named payloads and elements inside arrays and maps intact.
fn nullable_payload<'a>(plan: &'a Plan<'a>, mut value: &'a Value<'a>) -> Option<&'a Value<'a>> {
    while let Value::Named(name) = value {
        let Shape::Alias(alias) = plan.shapes().get(name)? else {
            return None;
        };
        value = alias;
    }
    if let Value::Nullable(inner) = value {
        Some(inner)
    } else {
        None
    }
}

fn tagged_case_symbols(ir: &IrSpec, case_schema: &str, tag_field: &str) -> Vec<String> {
    let IrSchemaKind::Object(object) = &ir.schemas[case_schema].kind else {
        unreachable!("tagged cases are planned from object schemas");
    };
    tagged_case_field_names(object, tag_field)
}

struct EncodeFieldParts {
    optional_increments: Vec<CodeBlock>,
    writes: Vec<CodeBlock>,
}

/// Count and write the same set of fields, including present `nil` values.
fn encode_fields(
    fields: &[WireField<'_>],
    tagged_locals: Option<&[String]>,
    scope: WireScope<'_>,
) -> Result<EncodeFieldParts, SigilStitchError> {
    let mut optional_increments = Vec::new();
    let mut writes = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let WireField {
            wire,
            symbol,
            mode,
            value,
        } = field;
        // Tagged match bindings already borrow their fields. For records, borrow
        // only when passing the field to a writer, not for the presence check.
        let receiver = || match tagged_locals {
            Some(locals) => sigil_quote!(Rust { $N(&locals[index]) }),
            None => sigil_quote!(Rust { value.$N(symbol) }),
        };
        let input = if tagged_locals.is_some() {
            receiver()?
        } else {
            sigil_quote!(Rust { &value.$N(symbol) })?
        };
        writes.push(match mode {
            FieldMode::Required => {
                let encoded = encode_expr(value, "writer", input, scope)?;
                sigil_quote!(Rust {
                    writer.write_string($S(*wire))?;
                    $C(encoded).map_err($L("|error|") error.at_field($S(*wire)))?;
                })?
            }
            FieldMode::Optional => {
                let receiver = receiver()?;
                optional_increments.push(sigil_quote!(Rust {
                    if $C(receiver).is_some() {
                        len += 1;
                    }
                })?);
                let encoded = encode_expr(value, "writer", sigil_quote!(Rust { present })?, scope)?;
                sigil_quote!(Rust {
                    if let Some(present) = $C(input) {
                        writer.write_string($S(*wire))?;
                        $C(encoded).map_err($L("|error|") error.at_field($S(*wire)))?;
                    }
                })?
            }
            FieldMode::OptionalNullable => {
                let receiver = receiver()?;
                optional_increments.push(sigil_quote!(Rust {
                    if !$C(receiver).is_missing() {
                        len += 1;
                    }
                })?);
                let encode = adapt_fn(value, WireDirection::Encode, scope)?;
                sigil_quote!(Rust {
                    writer.write_optional_nullable_field($S(*wire), $C(input), $C(encode))?;
                })?
            }
        });
    }
    Ok(EncodeFieldParts {
        optional_increments,
        writes,
    })
}

struct DecodeFieldParts {
    decls: Vec<CodeBlock>,
    arms: Vec<CodeBlock>,
    members: Vec<CodeBlock>,
}

/// Build local slot declarations, `match` arms, and struct member initializers
/// for decoding record or tagged-union fields in one pass.
fn decode_field_parts(
    fields: &[WireField<'_>],
    scope: WireScope<'_>,
) -> Result<DecodeFieldParts, SigilStitchError> {
    let mut decls = Vec::with_capacity(fields.len());
    let mut arms = Vec::with_capacity(fields.len());
    let mut members = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let WireField {
            wire,
            symbol,
            mode,
            value,
        } = field;
        let local = format!("decoded_{index}");
        let decoded = match mode {
            FieldMode::Required | FieldMode::Optional => decode_expr(value, "reader", scope)?,
            FieldMode::OptionalNullable => {
                let decode = adapt_fn(value, WireDirection::Decode, scope)?;
                sigil_quote!(Rust { reader.read_optional_nullable($C(decode)) })?
            }
        };
        decls.push(sigil_quote!(Rust {
            let mut $N(&local) = None;
        })?);
        arms.push(sigil_quote!(Rust {
            $S(*wire) => {
                if $N(&local).is_some() {
                    return Err(Error::DuplicateField($S(*wire).to_owned()));
                }
                $N(&local) = Some($C(decoded).map_err($L("|error|") error.at_field($S(*wire)))?);
            }
        })?);
        members.push(match mode {
            FieldMode::Required => sigil_quote!(Rust {
                $N(symbol): $N(&local).ok_or(Error::MissingField($S(*wire)))?,
            })?,
            FieldMode::Optional => sigil_quote!(Rust {
                $N(symbol): $N(&local),
            })?,
            FieldMode::OptionalNullable => sigil_quote!(Rust {
                $N(symbol): $N(&local).unwrap_or_default(),
            })?,
        });
    }
    Ok(DecodeFieldParts {
        decls,
        arms,
        members,
    })
}

fn string_enum_adapters(
    model: &TypeName,
    values: &[&str],
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let variants = string_enum_variants(values);
    let encode = sigil_quote!(Rust {
        let wire = match value {
            $for((variant, wire) in &variants) {
                $T(model.clone())::$N(variant) => $S(*wire),
            }
        };
        writer.write_string(wire)
    })?;
    let decode = sigil_quote!(Rust {
        let value = reader.read_str_slice()?;
        match value {
            $for((variant, wire) in &variants) {
                $S(*wire) => Ok($T(model.clone())::$N(variant)),
            }
            other => Err(Error::UnknownVariant(other.to_owned())),
        }
    })?;
    Ok((encode, decode))
}

fn integer_enum_adapters(
    model: &TypeName,
    values: &[i64],
) -> Result<(CodeBlock, CodeBlock), SigilStitchError> {
    let variants: Vec<(String, String)> = values
        .iter()
        .map(|value| (integer_enum_variant(*value), value.to_string()))
        .collect();
    let encode = sigil_quote!(Rust {
        writer.write_integer(&(*value as i64))
    })?;
    // `$L` carries a validated integer literal for each match pattern.
    let decode = sigil_quote!(Rust {
        let value: i64 = reader.read_integer()?;
        match value {
            $for((variant, literal) in &variants) {
                $L(literal.as_str()) => Ok($T(model.clone())::$N(variant)),
            }
            other => Err(Error::UnknownVariant(other.to_string())),
        }
    })?;
    Ok((encode, decode))
}

fn public_exports(
    name: &str,
    model: &TypeName,
    adapters: &AdapterNames,
) -> Result<[FunSpec; 2], SigilStitchError> {
    let stem = name.to_snake_case();
    let type_name = name.to_pascal_case();
    let encode_into = adapters.encoder(name);
    let decode_from = adapters.decoder(name);
    let encode_doc = format!("Encode `{type_name}` into MessagePack bytes.");
    let decode_doc = format!("Decode `{type_name}` from MessagePack bytes.");
    let encode = FunSpec::builder(&format!("encode_{stem}"))
        .doc(&encode_doc)
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of(
            "value",
            TypeName::reference(model.clone()),
        ))
        .returns(vec![result(type_application(
            TypeName::primitive("Vec"),
            vec![TypeName::primitive("u8")],
        ))])
        .body(sigil_quote!(Rust {
            crate::messagepack_runtime::encode(value, $N(encode_into))
        })?)
        .build()?;
    let decode = FunSpec::builder(&format!("decode_{stem}"))
        .doc(&decode_doc)
        .visibility(Visibility::Public)
        .add_param(ParameterSpec::of(
            "bytes",
            TypeName::slice(TypeName::primitive("u8")),
        ))
        .returns(vec![result(model.clone())])
        .body(sigil_quote!(Rust {
            crate::messagepack_runtime::decode(bytes, $N(decode_from))
        })?)
        .build()?;
    Ok([encode, decode])
}

fn scalar_runtime_stem(value: &Value<'_>) -> Option<&'static str> {
    match value {
        Value::Integer(_) => Some("integer"),
        Value::Number(_) => Some("number"),
        Value::String => Some("string"),
        Value::Boolean => Some("boolean"),
        Value::Binary => Some("binary"),
        Value::Named(_) | Value::Array(_) | Value::Map(..) | Value::Nullable(_) => None,
    }
}

/// A function path or closure adapting one `Value` in `direction` on a streaming
/// `Writer` or `Reader`. Direct scalars and named schemas pass their function
/// path without a wrapper closure.
pub(super) fn adapt_fn(
    value: &Value<'_>,
    direction: WireDirection,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    if let Some(stem) = scalar_runtime_stem(value) {
        return match direction {
            WireDirection::Encode => {
                let method = format!("write_{stem}");
                sigil_quote!(Rust { crate::messagepack_runtime::Writer::$N(method) })
            }
            WireDirection::Decode => {
                let method = format!("read_{stem}");
                sigil_quote!(Rust { crate::messagepack_runtime::Reader::$N(method) })
            }
        };
    }
    match value {
        Value::Named(name) => scope.adapter(name, direction),
        Value::Array(_) | Value::Map(..) | Value::Nullable(_) => match direction {
            WireDirection::Encode => {
                let body = encode_expr(value, "w", sigil_quote!(Rust { item })?, scope)?;
                // sigil-stitch 0.7.8 tokenizes Rust closure pipes as spaced binary `|` operators.
                sigil_quote!(Rust { $L("|w, item|") $C(body) })
            }
            WireDirection::Decode => {
                let body = decode_expr(value, "r", scope)?;
                sigil_quote!(Rust { $L("|r|") $C(body) })
            }
        },
        Value::Integer(_) | Value::Number(_) | Value::String | Value::Boolean | Value::Binary => {
            unreachable!("scalars handled above")
        }
    }
}

fn encode_expr(
    schema: &Value<'_>,
    writer: &str,
    value: CodeBlock,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    if let Some(stem) = scalar_runtime_stem(schema) {
        let method = format!("write_{stem}");
        return sigil_quote!(Rust { $N(writer).$N(method)($C(value)) });
    }
    match schema {
        Value::Array(inner) => {
            let inner_fn = adapt_fn(inner, WireDirection::Encode, scope)?;
            sigil_quote!(Rust { $N(writer).write_array($C(value), $C(inner_fn)) })
        }
        Value::Map(inner, required) => {
            let inner_fn = adapt_fn(inner, WireDirection::Encode, scope)?;
            if required.is_empty() {
                return sigil_quote!(Rust { $N(writer).write_map($C(value), $C(inner_fn)) });
            }
            sigil_quote!(Rust {{
                let entries = $C(value);
                if let Some(key) = [$for(key in required; separator = ", ") { $S(*key) }].into_iter().find($L("|key|") !entries.contains_key(*key)) {
                    Err(crate::error::Error::MissingField(key))
                } else {
                    $N(writer).write_map(entries, $C(inner_fn))
                }
            }})
        }
        Value::Nullable(inner) => {
            let inner_fn = adapt_fn(inner, WireDirection::Encode, scope)?;
            sigil_quote!(Rust { $N(writer).write_nullable($C(value), $C(inner_fn)) })
        }
        Value::Named(name) => {
            let method = scope.adapter(name, WireDirection::Encode)?;
            sigil_quote!(Rust { $C(method)($N(writer), $C(value)) })
        }
        Value::Integer(_) | Value::Number(_) | Value::String | Value::Boolean | Value::Binary => {
            unreachable!("scalars handled above")
        }
    }
}

fn decode_expr(
    schema: &Value<'_>,
    reader: &str,
    scope: WireScope<'_>,
) -> Result<CodeBlock, SigilStitchError> {
    if let Some(stem) = scalar_runtime_stem(schema) {
        let method = format!("read_{stem}");
        return sigil_quote!(Rust { $N(reader).$N(method)() });
    }
    match schema {
        Value::Array(inner) => {
            let inner_fn = adapt_fn(inner, WireDirection::Decode, scope)?;
            sigil_quote!(Rust { $N(reader).read_array($C(inner_fn)) })
        }
        Value::Map(inner, required) => {
            let inner_fn = adapt_fn(inner, WireDirection::Decode, scope)?;
            if required.is_empty() {
                return sigil_quote!(Rust { $N(reader).read_map($C(inner_fn)) });
            }
            sigil_quote!(Rust {
                $N(reader).read_map($C(inner_fn)).and_then($L("|entries|") {
                    $for(key in required) {
                        if !entries.contains_key($S(*key)) {
                            return Err(crate::error::Error::MissingField($S(*key)));
                        }
                    }
                    Ok(entries)
                })
            })
        }
        Value::Nullable(inner) => {
            let inner_fn = adapt_fn(inner, WireDirection::Decode, scope)?;
            sigil_quote!(Rust { $N(reader).read_nullable($C(inner_fn)) })
        }
        Value::Named(name) => {
            let method = scope.adapter(name, WireDirection::Decode)?;
            sigil_quote!(Rust { $C(method)($N(reader)) })
        }
        Value::Integer(_) | Value::Number(_) | Value::String | Value::Boolean | Value::Binary => {
            unreachable!("scalars handled above")
        }
    }
}

#[cfg(test)]
mod tests {
    use sigil_stitch::assert_rendered;
    use sigil_stitch::lang::rust::Rust;

    use super::*;
    use crate::generators::messagepack::IntegerKind;

    #[test]
    fn container_adapt_fn_renders_tight_closure_pipes() {
        let decode_block = adapt_fn(
            &Value::Nullable(Box::new(Value::Integer(IntegerKind::Int64))),
            WireDirection::Decode,
            WireScope::Local(&AdapterNames::default()),
        )
        .expect("decode container adapter closure builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            decode_block,
            "|r| r.read_nullable(crate::messagepack_runtime::Reader::read_integer)\n"
        );

        let encode_block = adapt_fn(
            &Value::Nullable(Box::new(Value::Integer(IntegerKind::Int64))),
            WireDirection::Encode,
            WireScope::Local(&AdapterNames::default()),
        )
        .expect("encode container adapter closure builds");
        assert_rendered!(
            Rust::new(),
            width = 120,
            encode_block,
            "|w, item| w.write_nullable(item, crate::messagepack_runtime::Writer::write_integer)\n"
        );
    }
}
