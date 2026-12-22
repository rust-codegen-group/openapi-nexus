use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::closed_sum::{
    ClosedSumCasePlan, ClosedSumEncoding, ClosedSumPlan, plan_tagged_union, plan_union,
};
use crate::generators::request_inputs::{
    RequestInputField, RequestInputFieldKind, RequestInputModel, RequestInputPlan,
};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{
    IrEnum, IrEnumValueType, IrObject, IrPrimitive, IrSchema, IrSchemaKind, IrSpec, IrTaggedUnion,
    IrTypeExpr, IrUnion,
};
use heck::ToPascalCase;
use sigil_stitch::lang::kotlin::Kotlin;
use sigil_stitch::prelude::*;
use sigil_stitch::spec::closed_sum_case_spec::ClosedSumCaseSpec;
use sigil_stitch::spec::closed_sum_spec::ClosedSumSpec;
use sigil_stitch::spec::where_spec::TypeArgument;

use super::config::{AllOfStrategy, UntaggedUnionStrategy};
use super::opaque;
use super::symbols::KotlinSymbols;
use super::util::{escape_kt_string, kt_decl_name, kt_primitive, kt_type_str};

use crate::generators::jvm::{
    NativeTagLookup, NativeTagged, TaggedCase, TaggedUnionStrategy, TaggedWire, TaggedWirePlans,
    discriminator_type,
};

const RENDER_WIDTH: usize = 100;

pub(super) fn opaque_runtime_needed(ir: &IrSpec) -> bool {
    opaque::is_needed(ir)
}

pub(crate) fn generate_model_files(
    ir: &IrSpec,
    package_name: &str,
    header: &str,
    request_inputs: &RequestInputPlan,
    strategy: UntaggedUnionStrategy,
    tagged_union_strategy: TaggedUnionStrategy,
    all_of_strategy: AllOfStrategy,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let mut files = Vec::new();
    let matching_ir = super::matching::wire_ir(ir, all_of_strategy);
    let wire_plans = TaggedWirePlans::build(ir, tagged_union_strategy);
    let mut symbols = KotlinSymbols::from_ir(
        ir,
        request_inputs
            .models()
            .iter()
            .map(|model| model.name.as_str()),
    );
    for (_name, schema) in &ir.schemas {
        let body = emit_model_body(
            schema,
            ir,
            &matching_ir,
            package_name,
            (strategy, all_of_strategy),
            &wire_plans,
            &mut symbols,
        )
        .map_err(|error| GeneratorError::emission(ArtifactKind::Model, &schema.name, error))?;
        let class_name = schema.name.to_pascal_case();
        let filename = format!("{class_name}.kt");
        let mut content = String::with_capacity(header.len() + body.len());
        content.push_str(header);
        content.push_str(&body);
        files.push(FileInfo::model(filename, content));
    }
    for model in request_inputs.models() {
        let file = request_input_model_file(model, package_name, header)
            .map_err(|error| GeneratorError::emission(ArtifactKind::Model, &model.name, error))?;
        files.push(file);
    }
    Ok(files)
}

fn request_input_model_file(
    model: &RequestInputModel,
    package_name: &str,
    header: &str,
) -> Result<FileInfo, SigilStitchError> {
    let class_name = model.name.to_pascal_case();
    let runtime_package = format!("{package_name}.runtime");
    let mut declaration =
        TypeSpec::builder(&class_name, TypeKind::Struct).visibility(Visibility::Public);
    for field in &model.fields {
        let ty = request_input_kt_type(field, &runtime_package);
        let ty = if field.required || matches!(ty, TypeName::Optional(_)) {
            ty
        } else {
            TypeName::optional(ty)
        };
        let mut parameter =
            ParameterSpec::builder(&kt_decl_name(&field.wire_name), ty).is_property();
        if !field.required {
            parameter = parameter.default_value(sigil_quote!(Kotlin { null })?);
        }
        declaration = declaration.add_primary_constructor_param(parameter.build()?);
    }

    let filename = format!("{class_name}.kt");
    let body = FileSpec::builder_with(&filename, Kotlin::new())
        .header(package_header(package_name)?)
        .add_type(declaration.build()?)
        .build()?
        .render(RENDER_WIDTH)?;
    let mut content = String::with_capacity(header.len() + body.len());
    content.push_str(header);
    content.push_str(&body);
    Ok(FileInfo::model(filename, content))
}

fn request_input_kt_type(field: &RequestInputField, runtime_package: &str) -> TypeName {
    match field.kind {
        RequestInputFieldKind::UploadFile { .. } => {
            TypeName::importable(runtime_package, "UploadFile")
        }
        RequestInputFieldKind::SchemaValue => kotlin_http_type(&field.type_expr),
    }
}

/// HTTP inputs and responses expose Any, not the Gson tree types used by adapters.
pub(super) fn kotlin_http_type(expr: &IrTypeExpr) -> TypeName {
    kotlin_value_type(expr, None, || TypeName::primitive("Any"))
}

fn emit_model_body(
    schema: &IrSchema,
    ir: &IrSpec,
    matching_ir: &IrSpec,
    package_name: &str,
    strategies: (UntaggedUnionStrategy, AllOfStrategy),
    wire_plans: &TaggedWirePlans<'_>,
    symbols: &mut KotlinSymbols,
) -> Result<String, SigilStitchError> {
    let (strategy, all_of_strategy) = strategies;
    let file_spec = match &schema.kind {
        IrSchemaKind::Object(obj) => emit_object(schema, obj, package_name, ir),
        IrSchemaKind::Enum(en) => emit_enum(schema, en, package_name),
        IrSchemaKind::Alias(expr) => emit_alias(schema, expr, package_name),
        IrSchemaKind::Union(u) => emit_union(
            schema,
            u,
            matching_ir,
            package_name,
            strategy,
            symbols,
            wire_plans,
        ),
        IrSchemaKind::Intersection(i) => {
            super::composition::emit(schema, i, ir, package_name, all_of_strategy)
        }
        IrSchemaKind::TaggedUnion(tu) => emit_tagged_union(
            schema,
            tu,
            ir,
            package_name,
            symbols,
            all_of_strategy,
            wire_plans,
        ),
    }?;
    file_spec.render(RENDER_WIDTH)
}

pub(super) fn package_header(package_name: &str) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Kotlin {
        package $L(format!("{package_name}.models"))
    })
}

// ---------------------------------------------------------------------------
// Object -> data class with primary constructor
// ---------------------------------------------------------------------------

fn emit_object(
    schema: &IrSchema,
    obj: &IrObject,
    package_name: &str,
    ir: &IrSpec,
) -> Result<FileSpec, SigilStitchError> {
    if obj.properties.is_empty()
        && let Some(values) = &obj.additional_properties
    {
        return super::dictionary::file(schema, values, package_name, ir);
    }
    let name = schema.name.to_pascal_case();

    let additional =
        super::additional_properties::AdditionalProperties::new(schema, obj, package_name, ir);

    let mut file =
        FileSpec::builder_with("model.kt", Kotlin::new()).header(package_header(package_name)?);

    let mut tb = TypeSpec::builder(&name, TypeKind::Struct).visibility(Visibility::Public);
    if let Some(doc) = &schema.description {
        tb = tb.doc(doc);
    }

    for (_json_name, prop) in &obj.properties {
        let field_name = kt_decl_name(&prop.name);
        let required = prop.required && !prop.nullable;
        let type_str = if required {
            kt_type_str(&prop.type_expr)
        } else {
            format!("{}?", kt_type_str(&prop.type_expr))
        };

        let mut param_builder =
            ParameterSpec::builder(&field_name, TypeName::primitive(&type_str)).is_property();
        if *_json_name != field_name {
            param_builder = param_builder.annotate_storage(serialized_name_annotation(_json_name));
        }
        if opaque::uses_alias(&prop.type_expr, ir) {
            param_builder = param_builder.annotate_storage(opaque::annotation(package_name));
        }
        if !required {
            param_builder = param_builder.default_value(CodeBlock::of("null", ())?);
        }
        let param = param_builder.build()?;
        tb = tb.add_primary_constructor_param(param);
    }

    if let Some(additional) = &additional {
        tb = tb
            .annotate(additional.annotation())
            .add_primary_constructor_param(additional.parameter()?)
            .add_method(additional.legacy_constructor()?);
    }
    file = file.add_type(tb.build()?);
    if let Some(additional) = &additional {
        file = file.add_type(additional.factory(package_name)?);
    }
    file.build()
}

fn serialized_name_annotation(json_name: &str) -> AnnotationSpec {
    AnnotationSpec::importable(TypeName::importable(
        "com.google.gson.annotations",
        "SerializedName",
    ))
    .arg(format!("\"{}\"", escape_kt_string(json_name)))
}

// ---------------------------------------------------------------------------
// Enum -> enum class
// ---------------------------------------------------------------------------

fn emit_enum(
    schema: &IrSchema,
    en: &IrEnum,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();

    let mut file =
        FileSpec::builder_with("model.kt", Kotlin::new()).header(package_header(package_name)?);

    if en.value_type == IrEnumValueType::Mixed {
        return emit_typealias(&name, "Any", schema.description.as_deref(), package_name);
    }

    let base_type = match en.value_type {
        IrEnumValueType::String => "String",
        IrEnumValueType::Integer => "Int",
        IrEnumValueType::Number => "Double",
        IrEnumValueType::Mixed => unreachable!(),
    };

    let mut tb = TypeSpec::builder(&name, TypeKind::Enum).visibility(Visibility::Public);
    if let Some(doc) = &schema.description {
        tb = tb.doc(doc);
    }

    tb = tb.add_primary_constructor_param(
        ParameterSpec::builder("value", TypeName::primitive(base_type))
            .is_property()
            .build()?,
    );

    for v in &en.values {
        let (variant_name, literal, raw_value) = match en.value_type {
            IrEnumValueType::String => {
                let s = v.value.as_str().ok_or_else(|| SigilStitchError::Render {
                    context: format!("enum {name} value"),
                    message: "expected a string enum value".into(),
                })?;
                (
                    s.to_pascal_case().replace(['-', ' '], ""),
                    format!("\"{}\"", escape_kt_string(s)),
                    s.to_string(),
                )
            }
            IrEnumValueType::Integer | IrEnumValueType::Number => {
                let n = v
                    .value
                    .as_number()
                    .ok_or_else(|| SigilStitchError::Render {
                        context: format!("enum {name} value"),
                        message: "expected a numeric enum value".into(),
                    })?;
                let variant = format!("N{}", n.to_string().replace(['-', '.'], "_"));
                let s = n.to_string();
                (variant, s.clone(), s)
            }
            IrEnumValueType::Mixed => unreachable!(),
        };

        let variant_name = if variant_name.is_empty() {
            "UNKNOWN".to_string()
        } else {
            variant_name
        };

        let mut ev = EnumVariantSpec::builder(&variant_name);
        ev = ev.annotate(serialized_name_annotation(&raw_value));
        ev = ev.constructor_argument(CodeBlock::of(&literal, ())?);
        tb = tb.add_variant(ev.build()?);
    }

    file = file.add_type(tb.build()?);
    file.build()
}

// ---------------------------------------------------------------------------
// Alias -> typealias
// ---------------------------------------------------------------------------

fn emit_alias(
    schema: &IrSchema,
    expr: &IrTypeExpr,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();
    let rhs = kt_type_str(expr);
    emit_typealias(&name, &rhs, schema.description.as_deref(), package_name)
}

// ---------------------------------------------------------------------------
// Union -> sealed class with typed cases
// ---------------------------------------------------------------------------

fn emit_union(
    schema: &IrSchema,
    union: &IrUnion,
    ir: &IrSpec,
    package_name: &str,
    strategy: UntaggedUnionStrategy,
    symbols: &KotlinSymbols,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<FileSpec, SigilStitchError> {
    let mut plan = plan_union(&schema.name, schema.description.as_deref(), union);
    if strategy == UntaggedUnionStrategy::Raw {
        plan.cases = vec![ClosedSumCasePlan {
            name: if plan.name == "VariantRaw" {
                "VariantRawVariant"
            } else {
                "VariantRaw"
            }
            .into(),
            payload: Some(IrTypeExpr::Any),
            doc: None,
            wire_name: None,
            is_null: false,
        }];
    }
    let adapter_name = symbols.adapter_name(&schema.name);
    let adapter =
        super::union::adapter(schema, &plan, ir, strategy, Some(wire_plans), adapter_name)?;
    closed_sum_file(&plan, package_name, adapter_name, adapter, None)
}

fn emit_tagged_union(
    schema: &IrSchema,
    tu: &IrTaggedUnion,
    ir: &IrSpec,
    package_name: &str,
    symbols: &KotlinSymbols,
    all_of_strategy: AllOfStrategy,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<FileSpec, SigilStitchError> {
    let mut plan = plan_tagged_union(&schema.name, schema.description.as_deref(), tu, ir);
    let adapter_name = symbols.adapter_name(&schema.name);
    let authored = wire_plans.tagged(
        &schema.name,
        &mut plan,
        |intersection| super::composition::is_composed(intersection, ir, all_of_strategy),
        true,
    );
    let (adapter, cases) = match &authored {
        TaggedWire::Typed(wire) => (
            super::tagged::adapter(&plan, wire, ir, adapter_name)?,
            Some(wire.cases.as_slice()),
        ),
        TaggedWire::Raw => (
            super::union::adapter(
                schema,
                &plan,
                ir,
                UntaggedUnionStrategy::Raw,
                None,
                adapter_name,
            )?,
            None,
        ),
        TaggedWire::Native(native) => (
            kotlin_closed_sum_adapter(&plan, adapter_name, native)?,
            None,
        ),
    };
    closed_sum_file(&plan, package_name, adapter_name, adapter, cases)
}

fn closed_sum_file(
    plan: &ClosedSumPlan,
    package_name: &str,
    adapter_name: &str,
    adapter: CodeBlock,
    cases: Option<&[TaggedCase]>,
) -> Result<FileSpec, SigilStitchError> {
    let mut sum = ClosedSumSpec::builder(&plan.name).visibility(Visibility::Public);
    for doc in &plan.docs {
        sum = sum.doc(doc);
    }
    sum = sum.annotate(
        AnnotationSpec::importable(TypeName::importable(
            "com.google.gson.annotations",
            "JsonAdapter",
        ))
        .args([
            format!("{adapter_name}::class"),
            "nullSafe = false".to_string(),
        ]),
    );
    for (index, case) in plan.cases.iter().enumerate() {
        sum = sum.add_case(kotlin_closed_sum_case(
            case,
            cases.map(|cases| &cases[index]),
        )?);
    }

    let mut file =
        FileSpec::builder_with("model.kt", Kotlin::new()).header(package_header(package_name)?);
    for import in kotlin_adapter_imports() {
        file = file.add_import(import);
    }
    file.add_closed_sum(sum.build()?).add_code(adapter).build()
}

fn kotlin_closed_sum_case(
    case: &ClosedSumCasePlan,
    authored: Option<&TaggedCase>,
) -> Result<ClosedSumCaseSpec, SigilStitchError> {
    let mut builder = ClosedSumCaseSpec::builder(&case.name);
    if let Some(doc) = &case.doc {
        builder = builder.doc(doc);
    }
    if let Some(payload) = &case.payload {
        let payload = authored
            .and_then(TaggedCase::projected_type)
            .unwrap_or_else(|| kotlin_type_name(payload));
        if authored.is_some_and(|case| case.case_owns_tag) {
            builder = builder
                .record_field(FieldSpec::of("value0", payload))
                .record_field(FieldSpec::of(
                    "discriminator",
                    TypeName::optional(discriminator_type()),
                ));
        } else {
            builder = builder.positional_payload(payload);
        }
    }
    builder.build()
}

pub(super) fn kotlin_type_name(expr: &IrTypeExpr) -> TypeName {
    kotlin_type_name_in(expr, None)
}

/// Authored model identities must remain distinct from an adapter's imports.
pub(super) fn kotlin_type_name_in(expr: &IrTypeExpr, models_package: Option<&str>) -> TypeName {
    kotlin_value_type(expr, models_package, || {
        TypeName::importable("com.google.gson", "JsonElement")
    })
}

fn kotlin_value_type(
    expr: &IrTypeExpr,
    models_package: Option<&str>,
    dynamic_value: fn() -> TypeName,
) -> TypeName {
    let builtin = |module: &str, name: &str| match models_package {
        Some(_) => TypeName::qualified(module, name),
        None => TypeName::primitive(name),
    };
    let child = |expr| kotlin_value_type(expr, models_package, dynamic_value);
    match expr {
        IrTypeExpr::ScalarEnum { representation, .. } => child(representation),
        IrTypeExpr::Named(name) => match models_package {
            Some(package) => TypeName::qualified(package, &name.to_pascal_case()),
            None => TypeName::primitive(&name.to_pascal_case()),
        },
        IrTypeExpr::Primitive(primitive) => builtin("kotlin", kt_primitive(primitive)),
        IrTypeExpr::Array(inner) => TypeName::application(
            builtin("kotlin.collections", "List"),
            vec![TypeArgument::Single(child(inner))],
        ),
        IrTypeExpr::Map(inner) => TypeName::application(
            builtin("kotlin.collections", "Map"),
            vec![
                TypeArgument::Single(builtin("kotlin", "String")),
                TypeArgument::Single(child(inner)),
            ],
        ),
        IrTypeExpr::Nullable(inner) => TypeName::optional(child(inner)),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => builtin("kotlin", "String"),
        IrTypeExpr::Union(_) | IrTypeExpr::Any => dynamic_value(),
    }
}

fn kotlin_adapter_imports() -> [ImportSpec; 12] {
    [
        ImportSpec::named("com.google.gson", "Gson"),
        ImportSpec::named("com.google.gson", "JsonElement"),
        ImportSpec::named("com.google.gson", "JsonNull"),
        ImportSpec::named("com.google.gson", "JsonObject"),
        ImportSpec::named("com.google.gson", "JsonParseException"),
        ImportSpec::named("com.google.gson", "JsonParser"),
        ImportSpec::named("com.google.gson", "TypeAdapter"),
        ImportSpec::named("com.google.gson.reflect", "TypeToken"),
        ImportSpec::named("com.google.gson.stream", "JsonReader"),
        ImportSpec::named("com.google.gson.stream", "JsonWriter"),
        ImportSpec::named("com.google.gson.annotations", "JsonAdapter"),
        ImportSpec::named("com.google.gson", "JsonPrimitive"),
    ]
}

fn kotlin_closed_sum_adapter(
    plan: &ClosedSumPlan,
    adapter_name: &str,
    native: &NativeTagged,
) -> Result<CodeBlock, SigilStitchError> {
    let read_dispatch =
        kotlin_adapter_read_dispatch(plan, native).map_err(|error| SigilStitchError::Render {
            context: format!("Kotlin {} Gson adapter read dispatch", plan.name),
            message: error.to_string(),
        })?;
    let write_cases = plan
        .cases
        .iter()
        .map(|case| {
            kotlin_adapter_write_case(plan, case).map_err(|error| SigilStitchError::Render {
                context: format!("Kotlin {} Gson adapter write case {}", plan.name, case.name),
                message: error.to_string(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let root_name = plan.name.as_str();

    sigil_quote!(Kotlin {
        private class $N(adapter_name) : TypeAdapter<$N(root_name)>() {
            private val gson = Gson()

            override fun read(reader: JsonReader): $N(root_name)? {
                val element = JsonParser.parseReader(reader)
                $C(read_dispatch)
            }

            override fun write(writer: JsonWriter, value: $N(root_name)?) {
                if (value == null) {
                    writer.nullValue()
                    return
                }
                when (value) {
                    $C_each(write_cases)
                }
            }
        }
    })
    .map_err(|error| SigilStitchError::Render {
        context: format!("Kotlin {} Gson adapter", plan.name),
        message: error.to_string(),
    })
}

fn kotlin_adapter_read_dispatch(
    plan: &ClosedSumPlan,
    native: &NativeTagged,
) -> Result<CodeBlock, SigilStitchError> {
    match native {
        NativeTagged::Field { tag, content_field } => {
            let read_tag = match tag {
                NativeTagLookup::JsonString(field) => sigil_quote!(Kotlin {
                    val tag = jsonObject[$S(field)]
                    val discriminator = if (tag != null && tag.isJsonPrimitive && tag.asJsonPrimitive.isString) tag.asString else null
                })?,
                NativeTagLookup::ScalarMappingKey(field) => sigil_quote!(Kotlin {
                    val tag = jsonObject[$S(field)]
                    val discriminator = if (tag != null && tag.isJsonPrimitive) tag.asString else null
                })?,
            };
            let branches = plan
                .cases
                .iter()
                .map(|case| kotlin_tagged_read_case(plan, case, content_field.as_deref()))
                .collect::<Result<Vec<_>, _>>()?;
            sigil_quote!(Kotlin {
                val jsonObject = element.asJsonObject
                $C(read_tag)
                return when (discriminator) {
                    $C_each(branches)
                    else -> throw JsonParseException($S(format!("unknown {} discriminator", plan.name)))
                }
            })
        }
        NativeTagged::ExternalKey => {
            let branches = plan
                .cases
                .iter()
                .map(|case| kotlin_external_read_case(plan, case))
                .collect::<Result<Vec<_>, _>>()?;
            sigil_quote!(Kotlin {
                val jsonObject = element.asJsonObject
                return when {
                    $C_each(branches)
                    else -> throw JsonParseException($S(format!("unknown {} variant", plan.name)))
                }
            })
        }
    }
}

fn kotlin_tagged_read_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
    content_field: Option<&str>,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = case.wire_name.as_deref().unwrap_or_default();
    let source = match content_field {
        Some(content_field) => sigil_quote!(Kotlin { jsonObject[$S(content_field)] })?,
        None => sigil_quote!(Kotlin { jsonObject })?,
    };
    let result = match &case.payload {
        Some(payload) => kotlin_adapter_read_value(plan, case, payload, source)?,
        None => sigil_quote!(Kotlin {
            $N(plan.name.as_str()).$N(case.name.as_str())
        })?,
    };
    sigil_quote!(Kotlin {
        $S(wire_name) -> $C(result)
    })
}

fn kotlin_external_read_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = case.wire_name.as_deref().unwrap_or_default();
    let source = sigil_quote!(Kotlin { jsonObject[$S(wire_name)] })?;
    let result = match &case.payload {
        Some(IrTypeExpr::StringLiteral(literal)) => sigil_quote!(Kotlin {
            if (JsonPrimitive($S(literal)) == $C(source)) $N(plan.name.as_str()).$N(case.name.as_str())($S(literal))
            else throw JsonParseException($S(format!("invalid {} payload for {}", plan.name, wire_name)))
        })?,
        Some(payload) => kotlin_adapter_read_value(plan, case, payload, source)?,
        None => sigil_quote!(Kotlin {
            $N(plan.name.as_str()).$N(case.name.as_str())
        })?,
    };
    sigil_quote!(Kotlin {
        jsonObject.has($S(wire_name)) -> $C(result)
    })
}

pub(super) fn kotlin_adapter_read_value(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
    payload: &IrTypeExpr,
    source: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let payload = payload.representation();
    let payload_type = kotlin_type_name(payload);
    let root_name = plan.name.as_str();
    let case_name = case.name.as_str();
    if matches!(
        payload,
        IrTypeExpr::Primitive(
            IrPrimitive::String
                | IrPrimitive::StringWithFormat(_)
                | IrPrimitive::Date
                | IrPrimitive::DateTime
                | IrPrimitive::Uuid,
        ) | IrTypeExpr::StringLiteral(_)
            | IrTypeExpr::StringEnum(_)
    ) {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asString)
        });
    }
    if matches!(payload, IrTypeExpr::Primitive(IrPrimitive::Boolean)) {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asBoolean)
        });
    }
    if matches!(payload, IrTypeExpr::Primitive(IrPrimitive::Integer)) {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asInt)
        });
    }
    if matches!(payload, IrTypeExpr::Primitive(IrPrimitive::IntegerWithFormat(format)) if format == "int64")
    {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asLong)
        });
    }
    if matches!(
        payload,
        IrTypeExpr::Primitive(IrPrimitive::IntegerWithFormat(_))
    ) {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asInt)
        });
    }
    if matches!(payload, IrTypeExpr::Primitive(IrPrimitive::NumberWithFormat(format)) if format == "float")
    {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asFloat)
        });
    }
    if matches!(
        payload,
        IrTypeExpr::Primitive(IrPrimitive::Number | IrPrimitive::NumberWithFormat(_))
    ) {
        return sigil_quote!(Kotlin {
            $N(root_name).$N(case_name)($C(source).asDouble)
        });
    }
    sigil_quote!(Kotlin {
        $N(root_name).$N(case_name)(gson.fromJson($C(source), object : TypeToken<$T(payload_type)>() {}.type))
    })
}

fn kotlin_adapter_write_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
) -> Result<CodeBlock, SigilStitchError> {
    let root_name = plan.name.as_str();
    let case_name = case.name.as_str();
    let body = match &plan.encoding {
        ClosedSumEncoding::Untagged => {
            unreachable!("untagged unions delegate declared payload types")
        }
        ClosedSumEncoding::Internal {
            discriminator_field,
        } => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                sigil_quote!(Kotlin {
                    val jsonObject = gson.toJsonTree(value.value0).asJsonObject
                    jsonObject.addProperty($S(discriminator_field), $S(wire_name))
                    gson.toJson(jsonObject, writer)
                })?
            } else {
                sigil_quote!(Kotlin {
                    val jsonObject = JsonObject()
                    jsonObject.addProperty($S(discriminator_field), $S(wire_name))
                    gson.toJson(jsonObject, writer)
                })?
            }
        }
        ClosedSumEncoding::Adjacent {
            discriminator_field,
            content_field,
        } => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                sigil_quote!(Kotlin {
                    val jsonObject = JsonObject()
                    jsonObject.addProperty($S(discriminator_field), $S(wire_name))
                    jsonObject.add($S(content_field), gson.toJsonTree(value.value0))
                    gson.toJson(jsonObject, writer)
                })?
            } else {
                sigil_quote!(Kotlin {
                    val jsonObject = JsonObject()
                    jsonObject.addProperty($S(discriminator_field), $S(wire_name))
                    gson.toJson(jsonObject, writer)
                })?
            }
        }
        ClosedSumEncoding::External => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                let check_literal = match &case.payload {
                    Some(IrTypeExpr::StringLiteral(literal)) => vec![sigil_quote!(Kotlin {
                        if (value.value0 != $S(literal)) {
                            throw JsonParseException($S(format!("invalid {} payload for {}", plan.name, wire_name)))
                        }
                    })?],
                    _ => Vec::new(),
                };
                sigil_quote!(Kotlin {
                    $C_each(check_literal)
                    val jsonObject = JsonObject()
                    jsonObject.add($S(wire_name), gson.toJsonTree(value.value0))
                    gson.toJson(jsonObject, writer)
                })?
            } else {
                sigil_quote!(Kotlin {
                    val jsonObject = JsonObject()
                    jsonObject.add($S(wire_name), JsonNull.INSTANCE)
                    gson.toJson(jsonObject, writer)
                })?
            }
        }
    };
    sigil_quote!(Kotlin {
        is $N(root_name).$N(case_name) -> {
            $C(body)
        }
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn emit_typealias(
    name: &str,
    rhs: &str,
    doc: Option<&str>,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let mut file =
        FileSpec::builder_with("model.kt", Kotlin::new()).header(package_header(package_name)?);

    let mut tb = TypeSpec::builder(name, TypeKind::TypeAlias).visibility(Visibility::Public);
    if let Some(d) = doc {
        tb = tb.doc(d);
    }
    tb = tb.extends(TypeName::primitive(rhs));

    file = file.add_type(tb.build()?);
    file.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_stitch::assert_rendered;

    #[test]
    fn multipart_input_constructor_preserves_its_public_types_and_defaults() {
        use crate::generators::multipart::MultipartValueEncoding;

        let field = |wire_name: &str, type_expr, required, kind| RequestInputField {
            wire_name: wire_name.into(),
            type_expr,
            required,
            content_type: "application/json".into(),
            value_encoding: MultipartValueEncoding::Json,
            kind,
        };
        let nullable = |ty| IrTypeExpr::Nullable(Box::new(ty));
        let string = IrTypeExpr::Primitive(IrPrimitive::String);
        let upload = RequestInputFieldKind::UploadFile {
            default_filename: "upload.bin".into(),
        };
        let binary = IrTypeExpr::Primitive(IrPrimitive::Binary);
        let model = RequestInputModel {
            name: "UploadMultipartRequestBody".into(),
            operation_id: "upload".into(),
            media_type: "multipart/form-data".into(),
            body_required: true,
            fields: vec![
                field("file", binary.clone(), true, upload.clone()),
                field("optional_file", binary, false, upload),
                field(
                    "when",
                    nullable(string.clone()),
                    true,
                    RequestInputFieldKind::SchemaValue,
                ),
                field(
                    "note",
                    nullable(string.clone()),
                    false,
                    RequestInputFieldKind::SchemaValue,
                ),
                field(
                    "details",
                    IrTypeExpr::Map(Box::new(IrTypeExpr::Array(Box::new(nullable(
                        IrTypeExpr::Union(vec![
                            string,
                            IrTypeExpr::Primitive(IrPrimitive::Boolean),
                        ]),
                    ))))),
                    true,
                    RequestInputFieldKind::SchemaValue,
                ),
                field(
                    "extra",
                    IrTypeExpr::Any,
                    false,
                    RequestInputFieldKind::SchemaValue,
                ),
            ],
        };
        let file = request_input_model_file(&model, "sdk", "// Test header\n\n").unwrap();
        assert_eq!(file.filename, "UploadMultipartRequestBody.kt");
        assert_eq!(
            file.content,
            r#"// Test header

package sdk.models

import sdk.runtime.UploadFile

data class UploadMultipartRequestBody(val `file`: UploadFile, val optionalFile: UploadFile? = null,
    val `when`: String?, val note: String? = null, val details: Map<String, List<Any?>>,
    val extra: Any? = null) {
}
"#
        );
    }

    #[test]
    fn dictionary_value_types_keep_qualified_model_identities() {
        let expr = IrTypeExpr::Map(Box::new(IrTypeExpr::Array(Box::new(IrTypeExpr::Nullable(
            Box::new(IrTypeExpr::Named("JsonElement".into())),
        )))));
        let value_type = kotlin_type_name_in(&expr, Some("sdk.models"));
        let token = crate::generators::type_application(
            TypeName::importable("com.google.gson.reflect", "TypeToken"),
            vec![kotlin_type_name_in(
                &IrTypeExpr::Named("TypeToken".into()),
                Some("sdk.models"),
            )],
        );
        let body = sigil_quote!(Kotlin {
            val values: $T(value_type)
            val token = object : $T(token)() {}
        })
        .unwrap();
        assert_rendered!(
            Kotlin::new(),
            width = 120,
            body,
            "import com.google.gson.reflect.TypeToken\n\nval values: kotlin.collections.Map<kotlin.String, kotlin.collections.List<sdk.models.JsonElement?>>\nval token = object: TypeToken<sdk.models.TypeToken>() {\n}\n",
        );
    }

    #[test]
    fn tagged_adapter_render_is_pinned() {
        let plan = ClosedSumPlan {
            name: "Choice".to_string(),
            docs: Vec::new(),
            cases: vec![ClosedSumCasePlan {
                name: "VariantString".to_string(),
                payload: Some(IrTypeExpr::Primitive(IrPrimitive::String)),
                doc: None,
                wire_name: Some("text".into()),
                is_null: false,
            }],
            encoding: ClosedSumEncoding::External,
        };
        let adapter =
            kotlin_closed_sum_adapter(&plan, "ChoiceJsonAdapter", &NativeTagged::ExternalKey)
                .unwrap();
        assert_rendered!(
            Kotlin::new(),
            width = 100,
            adapter,
            r#"private class ChoiceJsonAdapter: TypeAdapter<Choice>() {
    private val gson = Gson()

    override fun read (reader: JsonReader): Choice? {
        val element = JsonParser.parseReader(reader)
        val jsonObject = element.asJsonObject
        return when {
            jsonObject.has("text") -> Choice.VariantString(jsonObject["text"].asString)
            else -> throw JsonParseException("unknown Choice variant")
        }
    }

    override fun write(writer: JsonWriter, value: Choice?) {
        if (value == null) {
            writer.nullValue()
            return
        }
        when (value) {
            is Choice.VariantString -> {
                val jsonObject = JsonObject()
                jsonObject.add("text", gson.toJsonTree(value.value0))
                gson.toJson(jsonObject, writer)
            }
        }
    }
}
"#,
        );
    }
}
