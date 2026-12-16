//! Parser, IR lowering and shared wire-selection contracts.

mod additional_properties_lowering;
mod adjacent_envelope_inference;
mod array_empty_items_lowering;
mod boolean_component_schema_parsing;
mod fixed_single_field_tags;
mod inline_additional_union_lowering;
mod ir_scalar_enums;
mod nested_nullable_lowering;
mod optional_discriminator_union;
mod schema_exclusive_bounds;
mod tagged_allof_lowering;
mod union_wire_plan;
mod union_wire_selection_policies;
