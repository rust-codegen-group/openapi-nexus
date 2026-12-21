//! Python wire models are independent of the HTTP models: their keys are
//! verbatim, optional keys may be absent, and binary data stays as `bytes`.

use std::collections::BTreeMap;

use heck::{ToPascalCase as _, ToSnakeCase as _};
use sigil_stitch::error::SigilStitchError;
use sigil_stitch::lang::python::{Python, keyword_argument};
use sigil_stitch::prelude::{
    CodeBlock, FileSpec, FunSpec, ImportSpec, ParameterSpec, TypeKind, TypeName, TypeSpec,
    sigil_quote,
};
use sigil_stitch::spec::file_spec::FileSpecBuilder;
use unicode_normalization::UnicodeNormalization as _;

use super::PYTHON_LINE_LENGTH;
use crate::codegen::traits::file_writer::FileInfo;
use crate::config::UnknownFieldsPolicy;
use crate::generators::messagepack::{ExportPlan, ExportRejection, Field, Record, Shape, Value};
use crate::generators::{ArtifactKind, GeneratorError, type_application};

const RUNTIME: &str = include_str!("runtime/messagepack.py.txt");

fn has_fixed_keys(record: &Record<'_>) -> bool {
    !record.fields.is_empty() || !record.required_extra.is_empty()
}

// PEP 728 gives fixed keys their own types while keeping typed extra items
// flat on the wire. A pure dictionary needs neither TypedDict nor a backport.
fn needs_extensions(plan: &ExportPlan<'_>) -> bool {
    plan.schema.shapes().values().any(|shape| {
        matches!(shape, Shape::Record(record) if record.additional.is_some() && has_fixed_keys(record))
    })
}

pub(super) fn dependencies(plan: &ExportPlan<'_>) -> impl Iterator<Item = &'static str> {
    std::iter::once("msgpack>=1.1.0")
        .chain(needs_extensions(plan).then_some("typing-extensions>=4.13.0"))
}

pub(super) fn files(
    plan: &ExportPlan<'_>,
    package: &str,
    header: &str,
) -> Result<[FileInfo; 2], GeneratorError> {
    if package.eq_ignore_ascii_case("msgpack")
        || (needs_extensions(plan)
            && package
                .replace('-', "_")
                .eq_ignore_ascii_case("typing_extensions"))
    {
        return Err(ExportRejection::PythonPackageShadow(package.into()).into());
    }
    let names = Names::allocate(plan)?;
    let source = names
        .module(plan)
        .map_err(|error| GeneratorError::emission(ArtifactKind::Model, "messagepack.py", error))?;
    Ok([
        FileInfo::project(
            format!("{package}/messagepack.py"),
            format!("{header}{source}"),
        ),
        FileInfo::project(
            format!("{package}/_messagepack.py"),
            format!("{header}{RUNTIME}"),
        ),
    ])
}

struct Names<'a> {
    models: BTreeMap<&'a str, String>,
    exports: BTreeMap<&'a str, String>,
    typed_dict: &'static str,
    reject: bool,
}

impl<'a> Names<'a> {
    fn allocate(plan: &ExportPlan<'a>) -> Result<Self, ExportRejection> {
        let mut models = BTreeMap::new();
        let mut exports = BTreeMap::new();
        for &schema in plan.schema.shapes().keys() {
            // Python normalizes identifiers to NFKC, not the map keys and tags.
            let mut model: String = schema.to_pascal_case().nfkc().collect();
            if !model.starts_with(unicode_ident::is_xid_start)
                || matches!(
                    model.as_str(),
                    "False"
                        | "None"
                        | "True"
                        | "MessagePackError"
                        | "TypedDict"
                        | "Literal"
                        | "NotRequired"
                )
            {
                model.insert_str(0, "Model");
            }
            let suffix: String = schema.to_snake_case().nfkc().collect();
            if suffix.is_empty()
                || !suffix.chars().all(unicode_ident::is_xid_continue)
                || !model.chars().all(unicode_ident::is_xid_continue)
            {
                return Err(ExportRejection::InvalidPythonIdentifier(schema.into()));
            }
            let model_conflict = models.insert(model, schema);
            let export_conflict = if plan.exports.contains(schema) {
                exports.insert(suffix, schema)
            } else {
                None
            };
            if let Some(previous) = model_conflict.or(export_conflict) {
                return Err(ExportRejection::PythonCollision {
                    schema: schema.into(),
                    previous: previous.into(),
                });
            }
        }
        Ok(Self {
            models: models
                .into_iter()
                .map(|(name, schema)| (schema, name))
                .collect(),
            exports: exports
                .into_iter()
                .map(|(name, schema)| (schema, name))
                .collect(),
            typed_dict: if needs_extensions(plan) {
                "typing_extensions"
            } else {
                "typing"
            },
            reject: plan.unknown_fields == UnknownFieldsPolicy::Reject,
        })
    }

    fn module(&self, plan: &ExportPlan<'a>) -> Result<String, SigilStitchError> {
        let mut file = FileSpec::builder_with("messagepack.py", Python::new())
            .add_import(ImportSpec::named_as(".", "_messagepack", "_wire"))
            .add_import(ImportSpec::named_as(
                "._messagepack",
                "MessagePackError",
                "MessagePackError",
            ));
        for (schema, shape) in plan.schema.declarations() {
            let name = self.models[schema].as_str();
            let (ty, check) = match shape {
                Shape::Alias(value) => self.value(value)?,
                Shape::StringEnum(values) => (
                    TypeName::union(
                        values
                            .iter()
                            .copied()
                            .map(TypeName::string_literal)
                            .collect(),
                    ),
                    sigil_quote!(Python { _wire.enumeration([$for(value in values; separator = ", ") { $S(*value) }]) })?,
                ),
                Shape::IntegerEnum(values) => (
                    TypeName::union(
                        values
                            .iter()
                            .map(|value| TypeName::integer_literal(value.to_string()))
                            .collect(),
                    ),
                    sigil_quote!(Python { _wire.enumeration([$for(value in values; separator = ", ") { $L(value.to_string()) }]) })?,
                ),
                Shape::Record(record) => {
                    if !has_fixed_keys(record)
                        && let Some(additional) = &record.additional
                    {
                        self.dictionary(additional, &[])?
                    } else {
                        file = self.record(
                            file,
                            name,
                            &record.fields,
                            record.additional.as_ref(),
                            &record.required_extra,
                            None,
                        )?;
                        continue;
                    }
                }
                Shape::Tagged { field, cases } => {
                    let mut variants = Vec::new();
                    let mut choices = Vec::new();
                    for (index, case) in cases.iter().enumerate() {
                        let variant = format!("_{name}Case{index}");
                        file = self.record(
                            file,
                            &variant,
                            &case.fields,
                            None,
                            &[],
                            Some((field, case.tag)),
                        )?;
                        variants.push(TypeName::primitive(&variant));
                        choices.push((case.tag, check_name(&variant)));
                    }
                    (
                        TypeName::union(variants),
                        sigil_quote!(Python { _wire.tagged($S(*field), {$for((tag, check) in &choices; separator = ", ") { $S(*tag): $N(check.as_str()) }}) })?,
                    )
                }
            };
            file = file
                .add_type(
                    TypeSpec::builder(name, TypeKind::TypeAlias)
                        .extends(ty)
                        .build()?,
                )
                .add_code(sigil_quote!(Python { $N(check_name(name)) = $C(check) })?);
        }
        for (schema, suffix) in &self.exports {
            let name = self.models[schema].as_str();
            let check = check_name(name);
            file = file.add_function(
                FunSpec::builder(&format!("encode_{suffix}"))
                    .add_param(ParameterSpec::of("value", TypeName::primitive(name)))
                    .returns(vec![TypeName::primitive("bytes")])
                    .body(sigil_quote!(Python { return _wire.encode(value, $N(check.as_str())) })?)
                    .build()?,
            ).add_function(
                FunSpec::builder(&format!("decode_{suffix}"))
                    .add_param(ParameterSpec::of("data", TypeName::primitive("bytes")))
                    .returns(vec![TypeName::primitive(name)])
                    .body(sigil_quote!(Python { return $T(TypeName::importable("typing", "cast"))($N(name), _wire.decode(data, $N(check.as_str()))) })?)
                    .build()?,
            );
        }
        file.build()?.render(PYTHON_LINE_LENGTH)
    }

    fn record(
        &self,
        file: FileSpecBuilder,
        name: &str,
        fields: &[Field<'_>],
        additional: Option<&Value<'_>>,
        required_extra: &[&str],
        tag: Option<(&str, &str)>,
    ) -> Result<FileSpecBuilder, SigilStitchError> {
        let mut members = Vec::new();
        let mut checks = Vec::new();
        let mut required = Vec::new();
        if let Some((field, tag)) = tag {
            members.push((field, TypeName::string_literal(tag)));
            checks.push((field, sigil_quote!(Python { _wire.string })?));
            required.push(field);
        }
        for field in fields {
            let (mut ty, check) = self.value(&field.value)?;
            if field.required {
                required.push(field.wire);
            } else {
                ty = type_application(TypeName::importable("typing", "NotRequired"), vec![ty]);
            }
            members.push((field.wire, ty));
            checks.push((field.wire, check));
        }
        let (extra, additional) = if let Some(value) = additional {
            let (ty, check) = self.value(value)?;
            // Each required key and the fallback own a separate type and validator
            // in the emitted TypedDict and record check.
            for &key in required_extra {
                members.push((key, ty.clone()));
                checks.push((key, check.clone()));
                required.push(key);
            }
            let argument = keyword_argument(
                sigil_quote!(Python { extra_items })?,
                sigil_quote!(Python { $T(ty) })?,
            );
            (sigil_quote!(Python { , $C(argument) })?, check)
        } else {
            (
                CodeBlock::builder().build()?,
                sigil_quote!(Python { None })?,
            )
        };
        // Functional TypedDict syntax retains non-identifier keys and distinguishes
        // NotRequired[T] from T | None. A Python class declaration cannot do that.
        let model = sigil_quote!(Python {
            $N(name) = $T(TypeName::importable(self.typed_dict, "TypedDict"))($S(name), {$for((wire, ty) in members; separator = ", ") { $S(wire): $T(ty) }}$C(extra))
        })?;
        let reject = sigil_quote!(Python { $if(self.reject) { True } $else { False } })?;
        let validators = sigil_quote!(Python { {$for((wire, check) in checks; separator = ", ") { $S(wire): $C(check) }} })?;
        let keys =
            sigil_quote!(Python { [$for(wire in required; separator = ", ") { $S(wire) }] })?;
        let check = sigil_quote!(Python {
            $N(check_name(name)) = _wire.record($C(validators), $C(keys), $C(additional), $C(reject))
        })?;
        Ok(file.add_code(model).add_code(check))
    }

    fn dictionary(
        &self,
        inner: &Value<'_>,
        required: &[&str],
    ) -> Result<(TypeName, CodeBlock), SigilStitchError> {
        let (ty, check) = self.value(inner)?;
        let validator = if required.is_empty() {
            sigil_quote!(Python { _wire.dictionary($C(check)) })?
        } else {
            // Every key in this inline map uses the same value validator.
            sigil_quote!(Python {
                _wire.record({}, [$for(key in required; separator = ", ") { $S(*key) }], $C(check), False)
            })?
        };
        Ok((
            type_application(
                TypeName::primitive("dict"),
                vec![TypeName::primitive("str"), ty],
            ),
            validator,
        ))
    }

    fn value(&self, value: &Value<'_>) -> Result<(TypeName, CodeBlock), SigilStitchError> {
        let (ty, check) = match value {
            Value::String => ("str", "string"),
            Value::Boolean => ("bool", "boolean"),
            Value::Binary => ("bytes", "binary"),
            Value::Integer(kind) => ("int", kind.wire_name()),
            Value::Number(kind) => ("float", kind.wire_name()),
            Value::Named(schema) => {
                let name = &self.models[schema];
                return Ok((
                    TypeName::primitive(name),
                    sigil_quote!(Python { $N(check_name(name)) })?,
                ));
            }
            Value::Array(inner) => {
                let (ty, check) = self.value(inner)?;
                return Ok((
                    type_application(TypeName::primitive("list"), vec![ty]),
                    sigil_quote!(Python { _wire.array($C(check)) })?,
                ));
            }
            Value::Map(inner, required) => return self.dictionary(inner, required),
            Value::Nullable(inner) => {
                let (ty, check) = self.value(inner)?;
                return Ok((
                    TypeName::optional(ty),
                    sigil_quote!(Python { _wire.nullable($C(check)) })?,
                ));
            }
        };
        Ok((
            TypeName::primitive(ty),
            sigil_quote!(Python { _wire.$N(check) })?,
        ))
    }
}

fn check_name(name: &str) -> String {
    format!("_check_{name}")
}
