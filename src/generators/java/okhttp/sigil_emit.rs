use crate::codegen::traits::file_writer::FileInfo;
use crate::generators::closed_sum::{
    ClosedSumCasePlan, ClosedSumEncoding, ClosedSumPlan, plan_tagged_union, plan_union,
};
use crate::generators::request_inputs::{
    RequestInputFieldKind, RequestInputModel, RequestInputPlan,
};
use crate::generators::{ArtifactKind, GeneratorError};
use crate::ir::types::{
    IrEnum, IrEnumValueType, IrObject, IrPrimitive, IrSchema, IrSchemaKind, IrSpec, IrTaggedUnion,
    IrTypeExpr, IrUnion,
};
use heck::ToPascalCase;
use sigil_stitch::lang::java::Java;
use sigil_stitch::prelude::*;
use sigil_stitch::spec::closed_sum_case_spec::ClosedSumCaseSpec;
use sigil_stitch::spec::closed_sum_spec::ClosedSumSpec;
use sigil_stitch::spec::modifiers::DeclarationContext;
use sigil_stitch::spec::where_spec::TypeArgument;

use super::config::UntaggedUnionStrategy;
use super::util::{
    build_java_getter, escape_java_string, java_boxed_type_str, java_field_name, java_getter_name,
    java_primitive, java_primitive_boxed, java_type_str, type_uses_list, type_uses_map,
};

use crate::generators::jvm::{
    NativeTagLookup, NativeTagged, TaggedCase, TaggedUnionStrategy, TaggedWire, TaggedWirePlans,
    discriminator_type,
};

const RENDER_WIDTH: usize = 100;

pub(crate) fn generate_model_files(
    ir: &IrSpec,
    package_name: &str,
    header: &str,
    request_inputs: &RequestInputPlan,
    untagged_union_strategy: UntaggedUnionStrategy,
    tagged_union_strategy: TaggedUnionStrategy,
    all_of_strategy: super::config::AllOfStrategy,
) -> Result<Vec<FileInfo>, GeneratorError> {
    let mut files = Vec::new();
    let matching_ir = super::matching::wire_ir(ir, all_of_strategy);
    let wire_plans = TaggedWirePlans::build(ir, tagged_union_strategy);
    for (_name, schema) in &ir.schemas {
        let body = emit_model_body(
            schema,
            ir,
            &matching_ir,
            package_name,
            untagged_union_strategy,
            all_of_strategy,
            &wire_plans,
        )
        .map_err(|error| GeneratorError::emission(ArtifactKind::Model, &schema.name, error))?;
        let class_name = schema.name.to_pascal_case();
        let filename = format!("{class_name}.java");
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
    let filename = format!("{class_name}.java");
    let lang = Java::new();
    let context = DeclarationContext::Member;
    let runtime_package = format!("{package_name}.runtime");
    let mut members = CodeBlock::builder();
    let mut constructor = FunSpec::builder(&class_name)
        .visibility(Visibility::Public)
        .is_constructor();
    let mut assignments = CodeBlock::builder();
    let mut getters = Vec::with_capacity(model.fields.len());

    for field in &model.fields {
        let name = java_field_name(&field.wire_name);
        let ty = match field.kind {
            RequestInputFieldKind::UploadFile { .. } => {
                TypeName::importable(&runtime_package, "UploadFile")
            }
            RequestInputFieldKind::SchemaValue => api_value_type(&field.type_expr),
        };
        members.add_code(
            FieldSpec::builder(&name, ty.clone())
                .visibility(Visibility::Private)
                .is_readonly()
                .build()?
                .emit(&lang, context)?,
        );
        constructor = constructor.add_param(ParameterSpec::new(&name, ty.clone())?);
        assignments.add_code(sigil_quote!(Java { this.$N(name) = $N(name); })?);
        getters.push(
            FunSpec::builder(&java_getter_name(&field.wire_name))
                .visibility(Visibility::Public)
                .returns(vec![ty])
                .body(sigil_quote!(Java { return $N(name); })?)
                .build()?,
        );
    }

    members.add_line();
    members.add_code(
        constructor
            .body(assignments.build()?)
            .build()?
            .emit(&lang, context)?,
    );
    for getter in getters {
        members.add_line();
        members.add_code(getter.emit(&lang, context)?);
    }
    members.add_line();
    let members = members.build()?;
    // Java TypeSpec cannot express a final class in sigil-stitch 0.7.7. Only
    // quote the class shell; fields and functions are lowered in member context.
    let declaration = sigil_quote!(Java {
        public final class $N(class_name) {
            $C(members)
        }
    })?;
    let body = FileSpec::builder_with(&filename, lang)
        .header(package_header(package_name)?)
        .add_code(declaration)
        .build()?
        .render(RENDER_WIDTH)?;
    let mut content = String::with_capacity(header.len() + body.len());
    content.push_str(header);
    content.push_str(&body);
    Ok(FileInfo::model(filename, content))
}

pub(super) fn byte_array_type() -> TypeName {
    // Java lowers TypeName::array to List, not a JVM primitive array.
    TypeName::raw("byte[]")
}

/// Multipart values, nullable response slots and Gson type arguments need
/// reference types. Keep unconstrained HTTP payloads as Object, not JsonElement.
pub(super) fn api_value_type(expr: &IrTypeExpr) -> TypeName {
    match expr.representation() {
        IrTypeExpr::Named(name) => TypeName::primitive(&name.to_pascal_case()),
        IrTypeExpr::Primitive(IrPrimitive::Binary) => byte_array_type(),
        IrTypeExpr::Primitive(primitive) => TypeName::primitive(java_primitive_boxed(primitive)),
        IrTypeExpr::Array(inner) => TypeName::array(api_value_type(inner)),
        IrTypeExpr::Map(inner) => {
            TypeName::map(TypeName::primitive("String"), api_value_type(inner))
        }
        IrTypeExpr::Nullable(inner) => api_value_type(inner),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => TypeName::primitive("String"),
        IrTypeExpr::Union(_) | IrTypeExpr::Any => TypeName::primitive("Object"),
        IrTypeExpr::ScalarEnum { .. } => unreachable!("representation unwraps scalar enums"),
    }
}

fn emit_model_body(
    schema: &IrSchema,
    ir: &IrSpec,
    matching_ir: &IrSpec,
    package_name: &str,
    untagged_union_strategy: UntaggedUnionStrategy,
    all_of_strategy: super::config::AllOfStrategy,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<String, SigilStitchError> {
    let file_spec = match &schema.kind {
        IrSchemaKind::Object(obj) => emit_object(schema, obj, package_name),
        IrSchemaKind::Enum(en) => emit_enum(schema, en, package_name),
        IrSchemaKind::Alias(expr) => emit_alias(schema, expr, package_name),
        IrSchemaKind::Union(u) => emit_union(
            schema,
            u,
            matching_ir,
            package_name,
            untagged_union_strategy,
            wire_plans,
        ),
        IrSchemaKind::Intersection(i) => {
            super::composition::emit(schema, i, ir, package_name, all_of_strategy)
        }
        IrSchemaKind::TaggedUnion(tu) => {
            emit_tagged_union(schema, tu, ir, package_name, all_of_strategy, wire_plans)
        }
    }?;
    file_spec.render(RENDER_WIDTH)
}

pub(super) fn package_header(package_name: &str) -> Result<CodeBlock, SigilStitchError> {
    sigil_quote!(Java {
        package $L(format!("{package_name}.models"));
    })
}

// ---------------------------------------------------------------------------
// Object -> class with private fields, constructor, getters
// ---------------------------------------------------------------------------

fn emit_object(
    schema: &IrSchema,
    obj: &IrObject,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();

    let additional =
        super::additional_properties::AdditionalProperties::new(schema, obj, package_name);

    let mut file =
        FileSpec::builder_with("model.java", Java::new()).header(package_header(package_name)?);

    let needs_serialized_name = obj.properties.iter().any(|(json_name, prop)| {
        let field_name = java_field_name(&prop.name);
        *json_name != field_name
    });
    if needs_serialized_name {
        file = file.add_import(ImportSpec::named(
            "com.google.gson.annotations",
            "SerializedName",
        ));
    }

    let needs_list = obj
        .properties
        .iter()
        .any(|(_, prop)| type_uses_list(&prop.type_expr));
    if needs_list {
        file = file.add_import(ImportSpec::named("java.util", "List"));
    }

    let needs_map = obj
        .properties
        .iter()
        .any(|(_, prop)| type_uses_map(&prop.type_expr));
    if needs_map {
        file = file.add_import(ImportSpec::named("java.util", "Map"));
    }

    let mut tb = TypeSpec::builder(&name, TypeKind::Struct).visibility(Visibility::Public);
    if let Some(doc) = &schema.description {
        tb = tb.doc(doc);
    }

    // Fields
    for (json_name, prop) in &obj.properties {
        let field_name = java_field_name(&prop.name);
        let required = prop.required && !prop.nullable;
        let type_str = if required {
            java_type_str(&prop.type_expr)
        } else {
            java_boxed_type_str(&prop.type_expr)
        };

        let annotation = if *json_name != field_name {
            Some(format!(
                "@SerializedName(\"{}\")",
                escape_java_string(json_name)
            ))
        } else {
            None
        };

        let mut fb = FieldSpec::builder(&field_name, TypeName::primitive(&type_str))
            .visibility(Visibility::Private);
        if let Some(ann) = annotation {
            fb = fb.annotation(CodeBlock::of(&ann, ())?);
        }
        tb = tb.add_field(fb.build()?);
    }

    // Constructor
    let mut ctor = FunSpec::builder(&name);
    ctor = ctor.visibility(Visibility::Public);
    for (_json_name, prop) in &obj.properties {
        let field_name = java_field_name(&prop.name);
        let required = prop.required && !prop.nullable;
        let type_str = if required {
            java_type_str(&prop.type_expr)
        } else {
            java_boxed_type_str(&prop.type_expr)
        };
        ctor = ctor.add_param(ParameterSpec::new(
            &field_name,
            TypeName::primitive(&type_str),
        )?);
    }
    let assignment_fields: Vec<String> = obj
        .properties
        .iter()
        .map(|(_json_name, prop)| java_field_name(&prop.name))
        .collect();
    let ctor_body = sigil_quote!(Java {
        $for(field_name in &assignment_fields) {
            this.$L(field_name.as_str()) = $L(field_name.as_str());
        }
    })?;
    ctor = ctor.body(ctor_body);
    tb = tb.add_method(ctor.build()?);

    // Getters
    for (_json_name, prop) in &obj.properties {
        let field_name = java_field_name(&prop.name);
        let required = prop.required && !prop.nullable;
        let type_str = if required {
            java_type_str(&prop.type_expr)
        } else {
            java_boxed_type_str(&prop.type_expr)
        };
        let getter_name = java_getter_name(&prop.name);
        tb = tb.add_method(build_java_getter(&getter_name, &type_str, &field_name));
    }

    if let Some(additional) = &additional {
        tb = tb
            .annotate(additional.annotation())
            .extra_member(additional.storage()?)
            .add_method(additional.getter()?);
    }
    file = file.add_type(tb.build()?);
    if let Some(additional) = &additional {
        file = file.add_type(additional.factory(package_name)?);
    }
    file.build()
}

// ---------------------------------------------------------------------------
// Enum -> enum with value field
// ---------------------------------------------------------------------------

fn emit_enum(
    schema: &IrSchema,
    en: &IrEnum,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();

    let mut file =
        FileSpec::builder_with("model.java", Java::new()).header(package_header(package_name)?);

    if en.value_type == IrEnumValueType::Mixed {
        return emit_comment_class(&name, "Object", schema.description.as_deref(), package_name);
    }

    file = file.add_import(ImportSpec::named(
        "com.google.gson.annotations",
        "SerializedName",
    ));

    let base_type = match en.value_type {
        IrEnumValueType::String => "String",
        IrEnumValueType::Integer => "int",
        IrEnumValueType::Number => "double",
        IrEnumValueType::Mixed => unreachable!(),
    };

    let mut tb = TypeSpec::builder(&name, TypeKind::Enum).visibility(Visibility::Public);
    if let Some(doc) = &schema.description {
        tb = tb.doc(doc);
    }

    for v in &en.values {
        let (variant_name, literal, raw_value) = match en.value_type {
            IrEnumValueType::String => {
                let s = v.value.as_str().ok_or_else(|| SigilStitchError::Render {
                    context: format!("enum {name} value"),
                    message: "expected a string enum value".into(),
                })?;
                (
                    enum_variant_name(s),
                    format!("\"{}\"", escape_java_string(s)),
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
        ev = ev.annotation(CodeBlock::of(
            &format!("@SerializedName(\"{}\")", escape_java_string(&raw_value)),
            (),
        )?);
        ev = ev.constructor_argument(CodeBlock::of(&literal, ())?);
        tb = tb.add_variant(ev.build()?);
    }

    // Field, constructor, and getter (rendered after variants in Java)
    tb = tb.add_field(
        FieldSpec::builder("value", TypeName::primitive(base_type))
            .visibility(Visibility::Private)
            .is_readonly()
            .build()?,
    );

    let mut ctor = FunSpec::builder(&name);
    ctor = ctor.add_param(ParameterSpec::new("value", TypeName::primitive(base_type))?);
    let ctor_body = sigil_quote!(Java {
        this.value = value;
    })?;
    ctor = ctor.body(ctor_body);
    tb = tb.add_method(ctor.build()?);

    tb = tb.add_method(build_java_getter("getValue", base_type, "value"));

    file = file.add_type(tb.build()?);
    file.build()
}

// ---------------------------------------------------------------------------
// Alias -> wrapper class (Java has no typealias)
// ---------------------------------------------------------------------------

fn emit_alias(
    schema: &IrSchema,
    expr: &IrTypeExpr,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();
    let rhs = java_type_str(expr);
    emit_comment_class(&name, &rhs, schema.description.as_deref(), package_name)
}

// ---------------------------------------------------------------------------
// Union -> sealed interface with typed cases
// ---------------------------------------------------------------------------

fn emit_union(
    schema: &IrSchema,
    union: &IrUnion,
    ir: &IrSpec,
    package_name: &str,
    untagged_union_strategy: UntaggedUnionStrategy,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<FileSpec, SigilStitchError> {
    if union.members.is_empty()
        && !union.nullable
        && untagged_union_strategy != UntaggedUnionStrategy::Raw
    {
        return emit_empty_model(schema, package_name);
    }
    let mut plan = plan_union(&schema.name, schema.description.as_deref(), union);
    if untagged_union_strategy == UntaggedUnionStrategy::Raw {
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
    let adapter =
        super::union::adapter(schema, &plan, ir, untagged_union_strategy, Some(wire_plans))?;
    emit_closed_sum(&plan, package_name, adapter, None)
}

// ---------------------------------------------------------------------------
// TaggedUnion -> sealed interface with typed cases
// ---------------------------------------------------------------------------

fn emit_tagged_union(
    schema: &IrSchema,
    tu: &IrTaggedUnion,
    ir: &IrSpec,
    package_name: &str,
    all_of_strategy: super::config::AllOfStrategy,
    wire_plans: &TaggedWirePlans<'_>,
) -> Result<FileSpec, SigilStitchError> {
    if tu.variants.is_empty() {
        return emit_empty_model(schema, package_name);
    }
    let mut plan = plan_tagged_union(&schema.name, schema.description.as_deref(), tu, ir);
    let authored = wire_plans.tagged(
        &schema.name,
        &mut plan,
        |intersection| super::composition::is_composed(intersection, ir, all_of_strategy),
        false,
    );
    let (adapter, cases) = match &authored {
        TaggedWire::Typed(wire) => (
            super::tagged::adapter(&plan, wire, ir)?,
            Some(wire.cases.as_slice()),
        ),
        TaggedWire::Raw => (
            super::union::adapter(schema, &plan, ir, UntaggedUnionStrategy::Raw, None)?,
            None,
        ),
        TaggedWire::Native(native) => (java_closed_sum_adapter(&plan, native)?, None),
    };
    emit_closed_sum(&plan, package_name, adapter, cases)
}

fn emit_empty_model(schema: &IrSchema, package_name: &str) -> Result<FileSpec, SigilStitchError> {
    let name = schema.name.to_pascal_case();
    let mut file =
        FileSpec::builder_with("model.java", Java::new()).header(package_header(package_name)?);
    let mut type_builder = TypeSpec::builder(&name, TypeKind::Class).visibility(Visibility::Public);
    if let Some(doc) = &schema.description {
        type_builder = type_builder.doc(doc);
    }
    let constructor = FunSpec::builder(&name)
        .visibility(Visibility::Private)
        .body(sigil_quote!(Java {
            throw new AssertionError();
        })?)
        .build()?;
    type_builder = type_builder.add_method(constructor);
    file = file.add_type(type_builder.build()?);
    file.build()
}

fn emit_closed_sum(
    plan: &ClosedSumPlan,
    package_name: &str,
    adapter: CodeBlock,
    cases: Option<&[TaggedCase]>,
) -> Result<FileSpec, SigilStitchError> {
    let mut sum = ClosedSumSpec::builder(&plan.name).visibility(Visibility::Public);
    for doc in &plan.docs {
        sum = sum.doc(doc);
    }
    let adapter_name = format!("{}JsonAdapter", plan.name);
    sum = sum.annotate(
        AnnotationSpec::importable(TypeName::importable(
            "com.google.gson.annotations",
            "JsonAdapter",
        ))
        .args([
            format!("value = {adapter_name}.class"),
            "nullSafe = false".to_string(),
        ]),
    );
    for (index, case) in plan.cases.iter().enumerate() {
        sum = sum.add_case(java_closed_sum_case(
            case,
            cases.map(|cases| &cases[index]),
        )?);
    }

    let mut file =
        FileSpec::builder_with("model.java", Java::new()).header(package_header(package_name)?);
    for import in java_adapter_imports() {
        file = file.add_import(import);
    }
    file.add_closed_sum(sum.build()?).add_code(adapter).build()
}

fn java_closed_sum_case(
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
            .unwrap_or_else(|| java_type_name(payload, false));
        if authored.is_some_and(|case| case.case_owns_tag) {
            builder = builder
                .record_field(FieldSpec::of("value0", payload))
                .record_field(FieldSpec::of("discriminator", discriminator_type()));
        } else {
            builder = builder.positional_payload(payload);
        }
    }
    builder.build()
}

pub(super) fn java_type_name(expr: &IrTypeExpr, boxed: bool) -> TypeName {
    match expr {
        IrTypeExpr::ScalarEnum { representation, .. } => java_type_name(representation, boxed),
        IrTypeExpr::Named(name) => TypeName::primitive(&name.to_pascal_case()),
        IrTypeExpr::Primitive(primitive)
            if boxed
                && matches!(
                    primitive,
                    IrPrimitive::Integer
                        | IrPrimitive::IntegerWithFormat(_)
                        | IrPrimitive::Number
                        | IrPrimitive::NumberWithFormat(_)
                        | IrPrimitive::Boolean
                ) =>
        {
            // Boxed runtime helpers must not bind to same-package authored models.
            TypeName::qualified("java.lang", java_primitive_boxed(primitive))
        }
        IrTypeExpr::Primitive(primitive) => TypeName::primitive(java_primitive(primitive)),
        IrTypeExpr::Array(inner) => TypeName::application(
            TypeName::importable("java.util", "List"),
            vec![TypeArgument::Single(java_type_name(inner, true))],
        ),
        IrTypeExpr::Map(inner) => TypeName::application(
            TypeName::importable("java.util", "Map"),
            vec![
                TypeArgument::Single(TypeName::primitive("String")),
                TypeArgument::Single(java_type_name(inner, true)),
            ],
        ),
        IrTypeExpr::Nullable(inner) => java_type_name(inner, true),
        IrTypeExpr::StringLiteral(_) | IrTypeExpr::StringEnum(_) => TypeName::primitive("String"),
        IrTypeExpr::Union(_) | IrTypeExpr::Any => {
            TypeName::importable("com.google.gson", "JsonElement")
        }
    }
}

fn java_adapter_imports() -> [ImportSpec; 11] {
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
    ]
}

fn java_closed_sum_adapter(
    plan: &ClosedSumPlan,
    native: &NativeTagged,
) -> Result<CodeBlock, SigilStitchError> {
    let read_dispatch =
        java_adapter_read_dispatch(plan, native).map_err(|error| SigilStitchError::Render {
            context: format!("Java {} Gson adapter read dispatch", plan.name),
            message: error.to_string(),
        })?;
    let write_cases = plan
        .cases
        .iter()
        .map(|case| {
            java_adapter_write_case(plan, case).map_err(|error| SigilStitchError::Render {
                context: format!("Java {} Gson adapter write case {}", plan.name, case.name),
                message: error.to_string(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let adapter_name = format!("{}JsonAdapter", plan.name);
    let root_name = plan.name.as_str();
    let tree_gson = java_adapter_tree_gson()?.emit(&Java::new(), DeclarationContext::Member)?;

    sigil_quote!(Java {
        final class $N(adapter_name) extends TypeAdapter<$N(root_name)> {
            private final Gson gson = new Gson();
            $C(tree_gson)

            @Override
            public $N(root_name) read(JsonReader reader) throws java.io.IOException {
                JsonElement element = JsonParser.parseReader(reader);
                $C(read_dispatch)
            }

            @Override
            public void write(JsonWriter writer, $N(root_name) value) throws java.io.IOException {
                if (value == null) {
                    writer.nullValue();
                    return;
                }
                $C_each(write_cases)
            }
        }
    })
    .map_err(|error| SigilStitchError::Render {
        context: format!("Java {} Gson adapter", plan.name),
        message: error.to_string(),
    })
}

fn java_adapter_read_dispatch(
    plan: &ClosedSumPlan,
    native: &NativeTagged,
) -> Result<CodeBlock, SigilStitchError> {
    match native {
        NativeTagged::Field { tag, content_field } => {
            let read_tag = match tag {
                NativeTagLookup::JsonString(field) => sigil_quote!(Java {
                    JsonElement tag = object.get($S(field));
                    String discriminator = tag != null && tag.isJsonPrimitive() && tag.getAsJsonPrimitive().isString() ? tag.getAsString() : null;
                })?,
                NativeTagLookup::ScalarMappingKey(field) => sigil_quote!(Java {
                    JsonElement tag = object.get($S(field));
                    String discriminator = tag != null && tag.isJsonPrimitive() ? tag.getAsString() : null;
                })?,
            };
            let branches = plan
                .cases
                .iter()
                .map(|case| java_tagged_read_case(plan, case, content_field.as_deref()))
                .collect::<Result<Vec<_>, _>>()?;
            sigil_quote!(Java {
                JsonObject object = element.getAsJsonObject();
                $C(read_tag)
                $C_each(branches)
                throw new JsonParseException($S(format!("unknown {} discriminator", plan.name)));
            })
        }
        NativeTagged::ExternalKey => {
            let branches = plan
                .cases
                .iter()
                .map(|case| java_external_read_case(plan, case))
                .collect::<Result<Vec<_>, _>>()?;
            sigil_quote!(Java {
                JsonObject object = element.getAsJsonObject();
                $C_each(branches)
                throw new JsonParseException($S(format!("unknown {} variant", plan.name)));
            })
        }
    }
}

fn java_tagged_read_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
    content_field: Option<&str>,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = case.wire_name.as_deref().unwrap_or_default();
    let source = match content_field {
        Some(content_field) => sigil_quote!(Java { object.get($S(content_field)) })?,
        None => sigil_quote!(Java { object })?,
    };
    let result = match &case.payload {
        Some(payload) => java_adapter_read_value(plan, case, payload, source)?,
        None => sigil_quote!(Java {
            return $N(plan.name.as_str()).$N(case.name.as_str()).INSTANCE;
        })?,
    };
    sigil_quote!(Java {
        if ($S(wire_name).equals(discriminator)) {
            $C(result)
        }
    })
}

fn java_external_read_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
) -> Result<CodeBlock, SigilStitchError> {
    let wire_name = case.wire_name.as_deref().unwrap_or_default();
    let source = sigil_quote!(Java { object.get($S(wire_name)) })?;
    let result = match &case.payload {
        Some(IrTypeExpr::StringLiteral(literal)) => {
            let json_primitive = TypeName::qualified("com.google.gson", "JsonPrimitive");
            sigil_quote!(Java {
                if (!new $T(json_primitive)($S(literal)).equals($C(source))) {
                    throw new JsonParseException($S(format!("invalid {} payload for {}", plan.name, wire_name)));
                }
                return new $N(plan.name.as_str()).$N(case.name.as_str())($S(literal));
            })?
        }
        Some(payload) => java_adapter_read_value(plan, case, payload, source)?,
        None => sigil_quote!(Java {
            return $N(plan.name.as_str()).$N(case.name.as_str()).INSTANCE;
        })?,
    };
    sigil_quote!(Java {
        if (object.has($S(wire_name))) {
            $C(result)
        }
    })
}

pub(super) fn java_adapter_read_value(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
    payload: &IrTypeExpr,
    source: CodeBlock,
) -> Result<CodeBlock, SigilStitchError> {
    let payload = payload.representation();
    let payload_type = java_type_name(payload, true);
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
        return sigil_quote!(Java {
        return new $N(root_name).$N(case_name)($C(source).getAsString());
        });
    }
    if matches!(payload, IrTypeExpr::Primitive(IrPrimitive::Boolean)) {
        return sigil_quote!(Java {
        return new $N(root_name).$N(case_name)($C(source).getAsBoolean());
        });
    }
    if matches!(
        payload,
        IrTypeExpr::Primitive(
            IrPrimitive::Integer
                | IrPrimitive::IntegerWithFormat(_)
                | IrPrimitive::Number
                | IrPrimitive::NumberWithFormat(_)
        )
    ) {
        return sigil_quote!(Java {
            return new $N(root_name).$N(case_name)(gson.fromJson($C(source), $T(payload_type).class));
        });
    }
    sigil_quote!(Java {
        return new $N(root_name).$N(case_name)(gson.fromJson($C(source), new TypeToken<$T(payload_type)>() {}.getType()));
    })
}

pub(super) fn java_adapter_tree_gson() -> Result<FieldSpec, SigilStitchError> {
    // Only the final tree serializer retains explicit nulls. Keep member codecs
    // unchanged and derive the other writer settings from the same Gson so its
    // escaping, strictness, failure wrapping and state restoration stay intact.
    let initializer = sigil_quote!(Java { gson.newBuilder().serializeNulls().create() })
        .map_err(|error| SigilStitchError::Render {
            context: "Java union tree serializer initializer".to_string(),
            message: error.to_string(),
        })?
        .__sigil_trim_trailing_newline();
    FieldSpec::builder("treeGson", TypeName::importable("com.google.gson", "Gson"))
        .visibility(Visibility::Private)
        .is_readonly()
        .initializer(initializer)
        .build()
}

pub(super) fn java_adapter_write_case(
    plan: &ClosedSumPlan,
    case: &ClosedSumCasePlan,
) -> Result<CodeBlock, SigilStitchError> {
    let root_name = plan.name.as_str();
    let case_name = case.name.as_str();
    let body = match &plan.encoding {
        ClosedSumEncoding::Untagged => {
            if case.is_null {
                sigil_quote!(Java { writer.nullValue(); })?
            } else {
                sigil_quote!(Java {
                    treeGson.toJson(gson.toJsonTree((( $N(root_name).$N(case_name) ) value).value0()), writer);
                })?
            }
        }
        ClosedSumEncoding::Internal {
            discriminator_field,
        } => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                sigil_quote!(Java {
                    JsonObject object = gson.toJsonTree((( $N(root_name).$N(case_name) ) value).value0()).getAsJsonObject();
                    object.addProperty($S(discriminator_field), $S(wire_name));
                    treeGson.toJson(object, writer);
                })?
            } else {
                sigil_quote!(Java {
                    JsonObject object = new JsonObject();
                    object.addProperty($S(discriminator_field), $S(wire_name));
                    treeGson.toJson(object, writer);
                })?
            }
        }
        ClosedSumEncoding::Adjacent {
            discriminator_field,
            content_field,
        } => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                sigil_quote!(Java {
                    JsonObject object = new JsonObject();
                    object.addProperty($S(discriminator_field), $S(wire_name));
                    object.add($S(content_field), gson.toJsonTree((( $N(root_name).$N(case_name) ) value).value0()));
                    treeGson.toJson(object, writer);
                })?
            } else {
                sigil_quote!(Java {
                    JsonObject object = new JsonObject();
                    object.addProperty($S(discriminator_field), $S(wire_name));
                    treeGson.toJson(object, writer);
                })?
            }
        }
        ClosedSumEncoding::External => {
            let wire_name = case.wire_name.as_deref().unwrap_or_default();
            if case.payload.is_some() {
                let check_literal = match &case.payload {
                    Some(IrTypeExpr::StringLiteral(literal)) => vec![sigil_quote!(Java {
                        if (!$S(literal).equals((( $N(root_name).$N(case_name) ) value).value0())) {
                            throw new JsonParseException($S(format!("invalid {} payload for {}", plan.name, wire_name)));
                        }
                    })?],
                    _ => Vec::new(),
                };
                sigil_quote!(Java {
                    $C_each(check_literal)
                    JsonObject object = new JsonObject();
                    object.add($S(wire_name), gson.toJsonTree((( $N(root_name).$N(case_name) ) value).value0()));
                    treeGson.toJson(object, writer);
                })?
            } else {
                sigil_quote!(Java {
                    JsonObject object = new JsonObject();
                    object.add($S(wire_name), JsonNull.INSTANCE);
                    treeGson.toJson(object, writer);
                })?
            }
        }
    };
    sigil_quote!(Java {
        if (value instanceof $N(root_name).$N(case_name)) {
            $C(body)
            return;
        }
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn emit_comment_class(
    name: &str,
    underlying_type: &str,
    doc: Option<&str>,
    package_name: &str,
) -> Result<FileSpec, SigilStitchError> {
    let mut file =
        FileSpec::builder_with("model.java", Java::new()).header(package_header(package_name)?);
    if underlying_type.contains("List<") {
        file = file.add_import(ImportSpec::named("java.util", "List"));
    }
    if underlying_type.contains("Map<") {
        file = file.add_import(ImportSpec::named("java.util", "Map"));
    }

    let mut tb = TypeSpec::builder(name, TypeKind::Struct).visibility(Visibility::Public);
    if let Some(d) = doc {
        tb = tb.doc(d);
    }

    // Single field wrapping the underlying type
    tb = tb.add_field(
        FieldSpec::builder("value", TypeName::primitive(underlying_type))
            .visibility(Visibility::Private)
            .build()?,
    );

    // Constructor
    let mut ctor = FunSpec::builder(name);
    ctor = ctor.visibility(Visibility::Public);
    ctor = ctor.add_param(ParameterSpec::new(
        "value",
        TypeName::primitive(underlying_type),
    )?);
    let body = sigil_quote!(Java {
        this.value = value;
    })?;
    ctor = ctor.body(body);
    tb = tb.add_method(ctor.build()?);

    // Getter
    tb = tb.add_method(build_java_getter("getValue", underlying_type, "value"));

    file = file.add_type(tb.build()?);
    file.build()
}

fn enum_variant_name(s: &str) -> String {
    let upper: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if upper.is_empty() {
        "UNKNOWN".to_string()
    } else if upper.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        format!("N{upper}")
    } else {
        upper
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sigil_stitch::assert_rendered;

    #[test]
    fn multipart_input_is_final_with_legacy_boxed_and_open_types() {
        use crate::generators::multipart::MultipartValueEncoding;
        use crate::generators::request_inputs::RequestInputField;

        let field = |name: &str, ty, kind| RequestInputField {
            wire_name: name.into(),
            type_expr: ty,
            required: true,
            content_type: "application/json".into(),
            value_encoding: MultipartValueEncoding::Json,
            kind,
        };
        let value = RequestInputFieldKind::SchemaValue;
        let model = RequestInputModel {
            name: "UploadInput".into(),
            operation_id: "upload".into(),
            media_type: "multipart/form-data".into(),
            body_required: true,
            fields: vec![
                field(
                    "class",
                    IrTypeExpr::Primitive(IrPrimitive::Boolean),
                    value.clone(),
                ),
                field("extra", IrTypeExpr::Any, value.clone()),
                field(
                    "file",
                    IrTypeExpr::Primitive(IrPrimitive::Binary),
                    RequestInputFieldKind::UploadFile {
                        default_filename: "file".into(),
                    },
                ),
                field(
                    "rows",
                    IrTypeExpr::Map(Box::new(IrTypeExpr::Array(Box::new(
                        IrTypeExpr::Primitive(IrPrimitive::Binary),
                    )))),
                    value,
                ),
            ],
        };
        let file = request_input_model_file(&model, "sdk", "// Generated\n\n").unwrap();
        assert_eq!(file.filename, "UploadInput.java");
        assert_eq!(
            file.content,
            r#"// Generated

package sdk.models;

import java.util.List;
import java.util.Map;

import sdk.runtime.UploadFile;

public final class UploadInput {
    private final Boolean class_;
    private final Object extra;
    private final UploadFile file;
    private final Map<String, List<byte[]>> rows;

    public UploadInput(Boolean class_, Object extra, UploadFile file, Map<String,
        List<byte[]>> rows) {
        this.class_ = class_;
        this.extra = extra;
        this.file = file;
        this.rows = rows;
    }

    public Boolean getClass_() {
        return class_;
    }

    public Object getExtra() {
        return extra;
    }

    public UploadFile getFile() {
        return file;
    }

    public Map<String, List<byte[]>> getRows() {
        return rows;
    }

}
"#
        );
    }

    fn decode_case(payload: IrTypeExpr) -> CodeBlock {
        let case = ClosedSumCasePlan {
            name: "VariantValue".into(),
            payload: Some(payload.clone()),
            doc: None,
            wire_name: None,
            is_null: false,
        };
        let plan = ClosedSumPlan {
            name: "Choice".into(),
            docs: Vec::new(),
            cases: vec![case.clone()],
            encoding: ClosedSumEncoding::Untagged,
        };
        java_adapter_read_value(
            &plan,
            &case,
            &payload,
            sigil_quote!(Java { element }).expect("union decoder source expression builds"),
        )
        .expect("Java union decoder body builds")
    }

    #[test]
    fn primitive_union_decoders_qualify_boxed_runtime_types() {
        for (primitive, expected) in [
            (
                IrPrimitive::Integer,
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Integer.class));\n",
            ),
            (
                IrPrimitive::IntegerWithFormat("int32".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Integer.class));\n",
            ),
            (
                IrPrimitive::IntegerWithFormat("int64".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Long.class));\n",
            ),
            (
                IrPrimitive::IntegerWithFormat("custom".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Integer.class));\n",
            ),
            (
                IrPrimitive::Number,
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Double.class));\n",
            ),
            (
                IrPrimitive::NumberWithFormat("float".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Float.class));\n",
            ),
            (
                IrPrimitive::NumberWithFormat("double".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Double.class));\n",
            ),
            (
                IrPrimitive::NumberWithFormat("custom".into()),
                "return new Choice.VariantValue(gson.fromJson(element, java.lang.Double.class));\n",
            ),
        ] {
            assert_rendered!(
                Java::new(),
                width = 200,
                decode_case(IrTypeExpr::Primitive(primitive)),
                expected
            );
        }
    }

    #[test]
    fn union_type_tokens_distinguish_boxed_primitives_from_authored_models() {
        assert_rendered!(
            Java::new(),
            width = 200,
            decode_case(IrTypeExpr::Array(Box::new(IrTypeExpr::Primitive(
                IrPrimitive::Integer
            )))),
            "import java.util.List;\n\nreturn new Choice.VariantValue(gson.fromJson(element, new TypeToken<List<java.lang.Integer>>() {}.getType()));\n"
        );
        assert_rendered!(
            Java::new(),
            width = 200,
            decode_case(IrTypeExpr::Map(Box::new(IrTypeExpr::Array(Box::new(
                IrTypeExpr::Primitive(IrPrimitive::Boolean)
            ))))),
            "import java.util.List;\nimport java.util.Map;\n\nreturn new Choice.VariantValue(gson.fromJson(element, new TypeToken<Map<String, List<java.lang.Boolean>>>() {}.getType()));\n"
        );
        assert_rendered!(
            Java::new(),
            width = 200,
            decode_case(IrTypeExpr::Named("Integer".into())),
            "return new Choice.VariantValue(gson.fromJson(element, new TypeToken<Integer>() {}.getType()));\n"
        );
        assert_rendered!(
            Java::new(),
            width = 200,
            decode_case(IrTypeExpr::Array(Box::new(IrTypeExpr::Named(
                "Integer".into()
            )))),
            "import java.util.List;\n\nreturn new Choice.VariantValue(gson.fromJson(element, new TypeToken<List<Integer>>() {}.getType()));\n"
        );
    }

    #[test]
    fn closed_sum_adapter_render_is_pinned() {
        let plan = ClosedSumPlan {
            name: "Choice".to_string(),
            docs: Vec::new(),
            cases: vec![ClosedSumCasePlan {
                name: "VariantString".to_string(),
                payload: Some(IrTypeExpr::Primitive(IrPrimitive::String)),
                doc: None,
                wire_name: None,
                is_null: false,
            }],
            encoding: ClosedSumEncoding::Untagged,
        };
        let union = IrUnion {
            members: vec![IrTypeExpr::Primitive(IrPrimitive::String)],
            nullable: false,
            authored_wire: None,
        };
        let ir = crate::ir::lower::lower(
            crate::parser::parse_content_yaml(include_str!(
                "../../../../tests/fixtures/valid/minimal.yaml"
            ))
            .unwrap(),
        )
        .unwrap();
        let schema = IrSchema {
            name: "Choice".into(),
            description: None,
            deprecated: false,
            is_component: true,
            kind: IrSchemaKind::Union(union),
        };
        let adapter = super::super::union::adapter(
            &schema,
            &plan,
            &ir,
            UntaggedUnionStrategy::FirstMatch,
            None,
        )
        .unwrap();
        assert_rendered!(
            Java::new(),
            width = 100,
            adapter,
            r#"import com.google.gson.Gson;
import com.google.gson.JsonElement;
import com.google.gson.TypeAdapter;
import com.google.gson.stream.JsonReader;
import com.google.gson.stream.JsonWriter;

final class ChoiceJsonAdapter extends TypeAdapter<Choice> {
    private final Gson gson = new Gson();
    private final Gson treeGson = gson.newBuilder().serializeNulls().create();

    @Override
    public Choice read(JsonReader reader) throws java.io.IOException {
        JsonElement element = JsonParser.parseReader(reader);
        if (element.isJsonNull()) {
            return null;
        }
        int selected = -1;
        if (selected < 0 && matches0(element)) {
            selected = 0;
        }
        if (selected == 0) {
            return new Choice.VariantString(element.getAsString());
        }
        throw new JsonParseException("unknown Choice union value");
    }

    @Override
    public void write(JsonWriter writer, Choice value) throws java.io.IOException {
        if (value == null) {
            writer.nullValue();
            return;
        }
        if (value instanceof Choice.VariantString) {
            treeGson.toJson(gson.toJsonTree(((Choice.VariantString) value).value0()), writer);
            return;
        }
    }

    private static boolean matches0(JsonElement candidate) {
        return candidate.isJsonPrimitive() && candidate.getAsJsonPrimitive().isString();
    }
}
"#,
        );
    }
}
