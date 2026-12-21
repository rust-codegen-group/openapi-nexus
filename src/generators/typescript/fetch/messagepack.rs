//! Wire-only declarations and the schema table for the standalone TypeScript codec.
//! JSON models can rename properties and do not represent binary as Uint8Array.

use std::collections::BTreeMap;

use heck::ToPascalCase as _;
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::{RendererLang as _, typescript::TypeScript};
use sigil_stitch::prelude::{
    CodeBlock, FieldSpec, FileSpec, FunSpec, ParameterSpec, TypeKind, TypeName, TypeSpec,
    Visibility, sigil_quote,
};

use super::codegen::is_js_identifier;
use super::layout;
use super::plan::union_type;
use super::sigil_emit::build_type_alias;
use crate::codegen::traits::file_writer::FileInfo;
use crate::config::UnknownFieldsPolicy;
use crate::generators::messagepack::{ExportPlan, ExportRejection, Field, Shape, Value};
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const RUNTIME: &str = include_str!("project_files/messagepack.runtime.ts.txt");
const RUNTIME_IMPORT: &str = "./messagepack.runtime.js";

pub(super) fn files(plan: &ExportPlan<'_>, indent: &str) -> Result<[FileInfo; 2], GeneratorError> {
    let names = Names::allocate(plan)?;
    let module = names
        .module(plan, TypeScript::new().with_indent(indent))
        .map_err(|source| {
            GeneratorError::emission(ArtifactKind::Model, "messagepack.ts", source)
        })?;
    Ok([
        FileInfo::project("messagepack.ts".into(), module),
        FileInfo::project("messagepack.runtime.ts".into(), RUNTIME.into()),
    ])
}

struct Names<'a> {
    models: BTreeMap<&'a str, String>,
    binary: TypeName,
    record: TypeName,
}

impl<'a> Names<'a> {
    fn allocate(plan: &ExportPlan<'a>) -> Result<Self, ExportRejection> {
        let mut allocated = BTreeMap::new();
        for &schema in plan.schema.shapes().keys() {
            let mut name = schema.to_pascal_case();
            if !is_js_identifier(&name) || name == "MessagePackError" {
                name.insert(0, '_');
            }
            if let Some(previous) = allocated.insert(name, schema) {
                return Err(ExportRejection::TypeScriptCollision {
                    schema: schema.into(),
                    previous: previous.into(),
                });
            }
        }
        let utility = |name: &str| {
            if allocated.contains_key(name) {
                TypeName::qualified("globalThis", name)
            } else {
                TypeName::primitive(name)
            }
        };
        Ok(Self {
            binary: utility("Uint8Array"),
            record: utility("Record"),
            models: allocated
                .into_iter()
                .map(|(name, schema)| (schema, name))
                .collect(),
        })
    }

    fn dictionary(&self, element: TypeName) -> TypeName {
        type_application(
            self.record.clone(),
            vec![TypeName::primitive("string"), element],
        )
    }

    /// Build the public type and its runtime descriptor from the same wire value.
    fn value(&self, value: &Value<'_>) -> Result<(TypeName, CodeBlock), SigilStitchError> {
        Ok(match value {
            Value::Boolean => (TypeName::primitive("boolean"), string("boolean")?),
            Value::Integer(kind) => (TypeName::primitive("number"), string(kind.wire_name())?),
            Value::Number(kind) => (TypeName::primitive("number"), string(kind.wire_name())?),
            Value::String => (TypeName::primitive("string"), string("string")?),
            Value::Binary => (self.binary.clone(), string("binary")?),
            Value::Named(name) => (
                TypeName::primitive(&self.models[name]),
                layout::array(&[string("ref")?, string(name)?], 8)?,
            ),
            Value::Array(inner) => {
                let (ty, item) = self.value(inner)?;
                (
                    TypeName::array(ty),
                    layout::array(&[string("array")?, item], 8)?,
                )
            }
            Value::Map(inner, required) => {
                let (ty, item) = self.value(inner)?;
                if required.is_empty() {
                    (
                        self.dictionary(ty),
                        layout::array(&[string("map")?, item], 8)?,
                    )
                } else {
                    let keys = union_type(
                        required
                            .iter()
                            .copied()
                            .map(TypeName::string_literal)
                            .collect(),
                    );
                    // Both Record applications need the same value type.
                    let named = type_application(self.record.clone(), vec![keys, ty.clone()]);
                    (
                        TypeName::intersection(vec![self.dictionary(ty), named]),
                        record_descriptor("record", Vec::new(), Some((item, required)), 8)?,
                    )
                }
            }
            Value::Nullable(inner) => {
                let (ty, item) = self.value(inner)?;
                (
                    union_type(vec![ty, TypeName::primitive("null")]),
                    layout::array(&[string("nullable")?, item], 8)?,
                )
            }
        })
    }

    fn record(
        &self,
        name: &str,
        fields: &[Field<'_>],
        additional: Option<(&Value<'_>, &[&str])>,
        tag: Option<(&str, &str)>,
        ts: &TypeScript,
        column: usize,
    ) -> Result<(TypeSpec, CodeBlock), SigilStitchError> {
        let mut model = TypeSpec::builder(name, TypeKind::Interface);
        let label = if let Some((key, tag)) = tag {
            model = model.add_field(wire_field(ts, key, TypeName::string_literal(tag), true)?);
            tag
        } else {
            model = model.visibility(Visibility::Public);
            "record"
        };
        let mut entries = Vec::with_capacity(fields.len());
        let mut index_types = Vec::new();
        let mut extra = None;
        if let Some((value, required)) = additional {
            let (ty, descriptor) = self.value(value)?;
            // Required dictionary keys need a named declaration and validator
            // in addition to the index signature for all other entries.
            for &key in required {
                model = model.add_field(wire_field(ts, key, ty.clone(), true)?);
            }
            index_types.push(ty);
            extra = Some((descriptor, required));
        }
        for field in fields {
            let (ty, descriptor) = self.value(&field.value)?;
            if extra.is_some() {
                // The index signature and the named field both own this type.
                // Only undeclared keys use the additionalProperties validator.
                index_types.push(ty.clone());
            }
            model = model.add_field(wire_field(ts, field.wire, ty, field.required)?);
            entries.push(field_descriptor(field.wire, field.required, descriptor)?);
        }
        if extra.is_some() {
            if fields.iter().any(|field| !field.required) {
                index_types.push(TypeName::primitive("undefined"));
            }
            model = model.extends(self.dictionary(union_type(index_types)));
        }
        Ok((
            model.build()?,
            record_descriptor(label, entries, extra, column)?,
        ))
    }

    fn module(&self, plan: &ExportPlan<'_>, ts: TypeScript) -> Result<String, SigilStitchError> {
        let create = TypeName::importable(RUNTIME_IMPORT, "createCodecs");
        let reject = plan.unknown_fields == UnknownFieldsPolicy::Reject;
        let error_export =
            layout::inline_object(&[sigil_quote!(TypeScript { MessagePackError })?])?;
        let mut file = FileSpec::builder_with("messagepack.ts", ts.clone())
            .add_code(
                sigil_quote!(TypeScript { export $C(error_export) from $S(RUNTIME_IMPORT); })?,
            )
            .add_code(
                sigil_quote!(TypeScript { const codecs = $T(create)($L(reject.to_string())); })?,
            );
        for (&schema, shape) in plan.schema.shapes() {
            let name = &self.models[schema];
            // Keep the opening bracket on the call line even when the descriptor expands.
            let column = layout::fragment_width(&string(schema)?)? + "codecs.define(, );".len();
            let (model, descriptor) = match shape {
                Shape::Alias(value) => {
                    let (ty, descriptor) = self.value(value)?;
                    (build_type_alias(name, ty, None)?, descriptor)
                }
                Shape::Record(record) => self.record(
                    name,
                    &record.fields,
                    record
                        .additional
                        .as_ref()
                        .map(|extra| (extra, record.required_extra.as_slice())),
                    None,
                    &ts,
                    column,
                )?,
                Shape::StringEnum(values) => enumeration(name, values, column, |&s| {
                    Ok((TypeName::string_literal(s), string(s)?))
                })?,
                Shape::IntegerEnum(values) => enumeration(name, values, column, |n| {
                    let literal = n.to_string();
                    let item = sigil_quote!(TypeScript { $L(literal.as_str()) })?;
                    Ok((TypeName::integer_literal(literal), item))
                })?,
                Shape::Tagged { field, cases } => {
                    let mut members = Vec::with_capacity(cases.len());
                    let mut items = Vec::with_capacity(cases.len());
                    for (index, case) in cases.iter().enumerate() {
                        // '$' cannot appear in a PascalCase component identifier.
                        let variant = format!("{name}$Case{index}");
                        let (model, descriptor) = self.record(
                            &variant,
                            &case.fields,
                            None,
                            Some((field, case.tag)),
                            &ts,
                            6,
                        )?;
                        file = file.add_type(model);
                        members.push(TypeName::primitive(&variant));
                        items.push(descriptor);
                    }
                    let descriptor = layout::array(
                        &[
                            string("tagged")?,
                            string(field)?,
                            layout::tuple_rows(&items, 4)?,
                        ],
                        column,
                    )?;
                    (
                        build_type_alias(name, union_type(members), None)?,
                        descriptor,
                    )
                }
            };
            let descriptor = layout::inline(descriptor);
            file = file
                .add_type(model)
                .add_code(sigil_quote!(TypeScript { codecs.define($S(schema), $C(descriptor)); })?);
        }
        for &schema in plan.schema.shapes().keys() {
            if !plan.exports.contains(schema) {
                continue;
            }
            let name = &self.models[schema];
            file = file
                .add_function(
                    FunSpec::builder(&format!("encode{name}"))
                        .visibility(Visibility::Public)
                        .add_param(ParameterSpec::of("value", TypeName::primitive(name)))
                        .returns(vec![self.binary.clone()])
                        .body(
                            sigil_quote!(TypeScript { return codecs.encode($S(schema), value); })?,
                        )
                        .build()?,
                )
                .add_function(
                    FunSpec::builder(&format!("decode{name}"))
                        .visibility(Visibility::Public)
                        .add_param(ParameterSpec::of("bytes", self.binary.clone()))
                        .returns(vec![TypeName::primitive(name)])
                        .body(
                            sigil_quote!(TypeScript { return codecs.decode($S(schema), bytes); })?,
                        )
                        .build()?,
                );
        }
        file.build()?
            .with_lang(layout::TypeScript::from(ts))
            .render(100)
    }
}

fn wire_field(
    ts: &TypeScript,
    wire: &str,
    ty: TypeName,
    required: bool,
) -> Result<FieldSpec, SigilStitchError> {
    // FieldSpec takes an identifier, not an expression. Quote arbitrary property
    // names with the same string renderer used in the schema descriptor.
    let quoted;
    let name = if is_js_identifier(wire) {
        wire
    } else {
        quoted = ts.render_string_literal(wire);
        &quoted
    };
    let mut field = FieldSpec::builder(name, ty).is_readonly();
    if !required {
        field = field.is_optional();
    }
    field.build()
}

fn string(value: &str) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(TypeScript { $S(value) })
}

fn field_descriptor(
    wire: &str,
    required: bool,
    descriptor: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    layout::array(
        &[
            string(wire)?,
            sigil_quote!(TypeScript { $L(required.to_string()) })?,
            descriptor,
        ],
        6,
    )
}

fn record_descriptor(
    label: &str,
    mut entries: Vec<CodeBlock>,
    extra: Option<(CodeBlock, &[&str])>,
    column: usize,
) -> Result<CodeBlock, SigilStitchError> {
    if let Some((descriptor, required)) = &extra {
        for &key in *required {
            entries.push(field_descriptor(key, true, descriptor.clone())?);
        }
    }
    let mut items = vec![string(label)?, layout::tuple_rows(&entries, 4)?];
    items.extend(extra.map(|(descriptor, _)| descriptor));
    layout::array(&items, column)
}

fn enumeration<T>(
    name: &str,
    values: &[T],
    column: usize,
    literal: impl Fn(&T) -> Result<(TypeName, CodeBlock), SigilStitchError>,
) -> Result<(TypeSpec, CodeBlock), SigilStitchError> {
    let mut members = Vec::with_capacity(values.len());
    let mut items = Vec::with_capacity(values.len());
    for value in values {
        let (ty, item) = literal(value)?;
        members.push(ty);
        items.push(item);
    }
    Ok((
        build_type_alias(name, union_type(members), None)?,
        layout::array(&[string("enum")?, layout::array(&items, 4)?], column)?,
    ))
}
