use crate::ast::{FieldAttribute, FieldType, Model, Schema};
use crate::naming::{column_name, rust_identifier, table_name};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub enum GenerateError {
    UnsupportedArrayField { model: String, field: String },
}

fn validate_model_crud_support(model: &Model) -> Result<(), GenerateError> {
    for field in &model.fields {
        if field.is_array && !matches!(field.field_type, FieldType::Model(_)) {
            return Err(GenerateError::UnsupportedArrayField {
                model: model.name.clone(),
                field: field.name.clone(),
            });
        }
    }

    Ok(())
}
fn generate_update_data(model: &Model, output: &mut String) {
    output.push_str(&format!(
        "impl rustorm::executor::UpdateData<{}> for {}Update {{\n",
        model.name, model.name
    ));

    output.push_str("    fn columns(&self) -> Vec<&'static str> {\n");
    output.push_str("        let mut columns = Vec::new();\n");

    for field in update_data_fields(model) {
        output.push_str(&format!(
            "        if self.{}.is_some() {{\n",
            field_identifier(field)
        ));
        output.push_str(&format!(
            "            columns.push(\"{}\");\n",
            column_name(field)
        ));
        output.push_str("        }\n");
    }

    output.push_str("        columns\n");
    output.push_str("    }\n\n");

    output.push_str("    fn values(&self) -> Vec<rustorm::value::BindValue> {\n");
    output.push_str("        let mut values = Vec::new();\n");

    for field in update_data_fields(model) {
        let identifier = field_identifier(field);

        output.push_str(&format!(
            "        if let Some(value) = &self.{identifier} {{\n"
        ));

        if field.nullable {
            output.push_str("            match value {\n");
            output.push_str("                Some(value) => values.push(");
            generate_non_null_bind_value(field, "value", output);
            output.push_str("),\n");
            output.push_str(
                "                None => values.push(rustorm::value::BindValue::Null),\n",
            );
            output.push_str("            }\n");
        } else {
            output.push_str("            values.push(");
            generate_non_null_bind_value(field, "value", output);
            output.push_str(");\n");
        }

        output.push_str("        }\n");
    }

    output.push_str("        values\n");
    output.push_str("    }\n");
    output.push_str("}\n\n");
}
fn update_data_fields(model: &Model) -> Vec<&crate::ast::Field> {
    model
        .fields
        .iter()
        .filter(|field| {
            !matches!(field.field_type, FieldType::Model(_))
                && !field
                    .attributes
                    .iter()
                    .any(|attribute| matches!(attribute, FieldAttribute::Id))
        })
        .collect()
}
fn generate_update_struct(model: &Model, output: &mut String) {
    output.push_str(&format!(
        "#[derive(Debug, rustorm::serde::Serialize, rustorm::serde::Deserialize)]\npub struct {}Update {{\n",
        model.name
    ));

    for field in update_data_fields(model) {
        let rust_type = if field.nullable {
            format!(
                "Option<Option<{}>>",
                rust_type(&field.field_type, false, field.is_array)
            )
        } else {
            format!(
                "Option<{}>",
                rust_type(&field.field_type, false, field.is_array)
            )
        };

        output.push_str(&format!(
            "    pub {}: {},\n",
            field_identifier(field),
            rust_type
        ));
    }

    output.push_str("}\n\n");
}

fn is_back_reference(
    current_model: &str,
    relation: &ResolvedRelation,
    all_relations: &[ResolvedRelation],
) -> bool {
    // M2M relations are never back-references (no cycle risk typically)
    if matches!(relation.kind, RelationKind::ManyToMany) {
        return false;
    }

    // Only ManyToOne and OneToOne can be back-references
    if !matches!(
        relation.kind,
        RelationKind::ManyToOne | RelationKind::OneToOne
    ) {
        return false;
    }

    // Check if the target model has a forward relation pointing TO current model
    all_relations.iter().any(|r| {
        r.source_model == relation.target_model
            && r.target_model == current_model
            && matches!(r.kind, RelationKind::OneToMany | RelationKind::OneToOne)
            && r.field_name != relation.field_name // Not the same relation reversed
    })
}

fn generate_model_entity(
    model: &Model,
    relations: &[ResolvedRelation],
    output: &mut String,
) -> Result<(), GenerateError> {
    // ✅ NEW: Per-file imports for modular generation
    output.push_str("use std::sync::Arc;\n");
    // ✅ Existing cross-model imports ke BAAD yeh add karo
    output.push_str("use rustorm::{\n");
    output.push_str("    entity::{Column, Entity, RelationKey");

    // Check which relation loaders are needed
    let has_one_to_many = relations
        .iter()
        .any(|r| r.source_model == model.name && matches!(r.kind, RelationKind::OneToMany));
    let has_many_to_many = relations
        .iter()
        .any(|r| r.source_model == model.name && matches!(r.kind, RelationKind::ManyToMany));
    let has_many_to_one = relations
        .iter()
        .any(|r| r.source_model == model.name && matches!(r.kind, RelationKind::ManyToOne));
    let has_one_to_one = relations
        .iter()
        .any(|r| r.source_model == model.name && matches!(r.kind, RelationKind::OneToOne));

    if has_one_to_many || has_many_to_many {
        output.push_str(", RelationLoader");
    }
    if has_many_to_one || has_one_to_one {
        output.push_str(", SingleRelationLoader");
    }

    output.push_str("},\n");
    output.push_str("    field::Field,\n");

    if has_many_to_one || has_one_to_one || has_many_to_many || has_one_to_many {
        output.push_str("    query::relation::{Relation");
        if has_many_to_many {
            output.push_str(", ManyToMany");
        }
        if has_many_to_one {
            output.push_str(", ManyToOne");
        }
        if has_one_to_one {
            output.push_str(", OneToOne");
        }
        output.push_str("},\n");
    }

    output.push_str("};\n\n");

    // ✅ NEW: Import sibling models for cross-references
    // Collect all related model names
    let mut related_models: Vec<&str> = relations
        .iter()
        .filter(|r| r.source_model == model.name)
        .map(|r| r.target_model.as_str())
        .collect();
    related_models.sort();
    related_models.dedup();

    for related in &related_models {
        let module_name = to_snake_case(related);
        output.push_str(&format!("use super::{}::{}Model;\n", module_name, related));
        output.push_str(&format!("use super::{}::{};\n", module_name, related));
    }

    // ✅ ADD THIS — Import own types from types.rs
    let self_module = to_snake_case(&model.name);
    output.push_str(&format!("use super::{}::types::*;\n", self_module));

    if !related_models.is_empty() {
        output.push('\n');
    }
    let model_struct = format!("{}Model", model.name);

    output.push_str(
        "#[derive(Debug, rustorm::serde::Serialize, rustorm::serde::Deserialize, sqlx::FromRow)]\n",
    );
    output.push_str(&format!("pub struct {model_struct} {{\n"));

    for field in &model.fields {
        if matches!(field.field_type, FieldType::Model(_)) {
            let relation = relations.iter().find(|relation| {
                relation.source_model == model.name && relation.field_name == field.name
            });

            let relation_type = relation_model_type(field, relation);

            output.push_str("    #[sqlx(skip)]\n");

            // Add #[serde(skip)] for back-references to prevent circular serialization
            if let Some(rel) = relation
                && is_back_reference(&model.name, rel, relations)
            {
                output.push_str("    #[serde(skip)]\n");
            }

            output.push_str(&format!(
                "    pub {}: {},\n",
                field_identifier(field),
                relation_type
            ));

            continue;
        }

        let rust_field_name = field_identifier(field);
        let db_column_name = column_name(field);

        // If @map attribute exists and DB name differs from Rust field name, add #[sqlx(rename)]
        if rust_field_name != db_column_name {
            output.push_str(&format!("    #[sqlx(rename = \"{}\")]\n", db_column_name));
        }

        let rust_type = rust_type(&field.field_type, field.nullable, field.is_array);

        output.push_str(&format!("    pub {}: {},\n", rust_field_name, rust_type));
    }

    output.push_str("}\n\n");

    output.push_str(&format!("pub struct {};\n\n", model.name));
    validate_model_crud_support(model)?;

    output.push_str(&format!("impl Entity for {} {{\n", model.name));
    output.push_str(&format!("    type Model = {model_struct};\n"));
    output.push_str(&format!(
        "    const TABLE: &'static str = \"{}\";\n",
        table_name(model)
    ));

    output.push_str("    const COLUMNS: &'static [Column] = &[\n");

    for field in &model.fields {
        if matches!(field.field_type, FieldType::Model(_)) {
            continue;
        }

        output.push_str(&format!(
            "        Column::new(\"{}\"),\n",
            column_name(field)
        ));
    }

    output.push_str("    ];\n");
    output.push_str("}\n\n");

    output.push_str(&format!("impl {} {{\n", model.name));

    for field in &model.fields {
        if matches!(field.field_type, FieldType::Model(_)) {
            continue;
        }

        let rust_type = rust_type(&field.field_type, field.nullable, field.is_array);

        output.push_str("    #[allow(non_upper_case_globals)]\n");
        output.push_str(&format!(
            "    pub const {}: Field<Self, {}> = Field::new(\"{}\");\n\n",
            field_identifier(field),
            rust_type,
            column_name(field)
        ));
    }

    for relation in relations {
        if relation.source_model != model.name {
            continue;
        }

        output.push_str("    #[allow(non_upper_case_globals)]\n");

        match relation.kind {
            RelationKind::OneToMany => {
                output.push_str(&format!(
                    "    pub const {}: Relation<Self, {}> = \
         Relation::new(Self::{}, {}::{});\n\n",
                    rust_identifier(&relation.field_name),
                    relation.target_model,
                    rust_identifier(&relation.source_field),
                    relation.target_model,
                    rust_identifier(&relation.target_field),
                ));
            }

            RelationKind::ManyToOne => {
                output.push_str(&format!(
                    "    pub const {}: Relation<Self, {}, ManyToOne> = \
         Relation::new(Self::{}, {}::{});\n\n",
                    rust_identifier(&relation.field_name),
                    relation.target_model,
                    rust_identifier(&relation.source_field),
                    relation.target_model,
                    rust_identifier(&relation.target_field),
                ));
            }

            RelationKind::OneToOne => {
                output.push_str(&format!(
                    "    pub const {}: Relation<Self, {}, OneToOne> = \
         Relation::new(Self::{}, {}::{});\n\n",
                    rust_identifier(&relation.field_name),
                    relation.target_model,
                    rust_identifier(&relation.source_field),
                    relation.target_model,
                    rust_identifier(&relation.target_field),
                ));
            }
            RelationKind::ManyToMany => {
                output.push_str(&format!(
                    "    pub const {}: Relation<Self, {}, ManyToMany> =\n",
                    rust_identifier(&relation.field_name),
                    relation.target_model,
                ));

                output.push_str(&format!(
                    "        Relation::<Self, {}, ManyToMany>::many_to_many(\n",
                    relation.target_model,
                ));

                output.push_str(&format!(
                    "            Self::{},\n",
                    rust_identifier(&relation.source_field),
                ));

                output.push_str(&format!(
                    "            {}::{},\n",
                    relation.target_model,
                    rust_identifier(&relation.target_field),
                ));

                output.push_str(&format!(
                    "            \"{}\",\n",
                    relation.pivot_table.as_deref().unwrap_or_default(),
                ));

                output.push_str(&format!(
                    "            Column::new(\"{}\"),\n",
                    relation.pivot_from.as_deref().unwrap_or_default(),
                ));

                output.push_str(&format!(
                    "            Column::new(\"{}\"),\n",
                    relation.pivot_to.as_deref().unwrap_or_default(),
                ));

                output.push_str("        );\n\n");
            }
        }
    }

    output.push_str("}\n\n");

    generate_relation_key(model, output);
    generate_relations_for_model(model, relations, output);
    Ok(())
}

fn generate_create_struct(model: &Model, output: &mut String) {
    output.push_str(&format!(
        "#[derive(Debug, rustorm::serde::Serialize, rustorm::serde::Deserialize)]\npub struct {}Create {{\n",
        model.name
    ));

    for field in &model.fields {
        if matches!(field.field_type, FieldType::Model(_)) || field.is_array {
            continue;
        }
        if field.is_array {
            continue;
        }

        let is_id = field
            .attributes
            .iter()
            .any(|attribute| matches!(attribute, FieldAttribute::Id));

        if is_id {
            continue;
        }
        if field.attributes.iter().any(|a| {
            matches!(
                a,
                FieldAttribute::Default(crate::ast::DefaultValue::Now)
                    | FieldAttribute::Default(crate::ast::DefaultValue::AutoIncrement)
            )
        }) {
            continue;
        }

        let rust_type = rust_type(&field.field_type, field.nullable, field.is_array);

        output.push_str(&format!(
            "    pub {}: {},\n",
            field_identifier(field),
            rust_type
        ));
    }

    output.push_str("}\n\n");
}
fn generate_insert_data(model: &Model, output: &mut String) {
    output.push_str(&format!(
        "impl rustorm::executor::InsertData<{}> for {}Create {{\n",
        model.name, model.name
    ));

    output.push_str("    fn columns(&self) -> &'static [&'static str] {\n");
    output.push_str("        &[");

    let fields = create_data_fields(model);

    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }

        output.push_str(&format!("\"{}\"", column_name(field)));
    }

    output.push_str("]\n");
    output.push_str("    }\n\n");

    output.push_str("    fn values(&self) -> Vec<rustorm::value::BindValue> {\n");
    output.push_str("        vec![\n");

    for field in &fields {
        output.push_str("            ");
        generate_bind_value(field, output);
        output.push_str(",\n");
    }

    output.push_str("        ]\n");
    output.push_str("    }\n");
    output.push_str("}\n\n");
}

fn create_data_fields(model: &Model) -> Vec<&crate::ast::Field> {
    model
        .fields
        .iter()
        .filter(|field| {
            // Exclude model relations
            if matches!(field.field_type, FieldType::Model(_)) {
                return false;
            }

            // Exclude @id fields
            if field
                .attributes
                .iter()
                .any(|a| matches!(a, FieldAttribute::Id))
            {
                return false;
            }

            // Exclude fields with @default(now()) or @default(autoincrement())
            if field.attributes.iter().any(|a| {
                matches!(
                    a,
                    FieldAttribute::Default(crate::ast::DefaultValue::Now)
                        | FieldAttribute::Default(crate::ast::DefaultValue::AutoIncrement)
                )
            }) {
                return false;
            }

            true
        })
        .collect()
}

fn generate_bind_value(field: &crate::ast::Field, output: &mut String) {
    let value = format!("self.{}", field_identifier(field));

    if field.nullable {
        output.push_str(&format!("match &{value} {{\n"));

        output.push_str("                Some(value) => ");
        generate_non_null_bind_value(field, "value", output);
        output.push_str(",\n");

        output.push_str("                None => rustorm::value::BindValue::Null,\n");

        output.push_str("            }");
    } else {
        generate_non_null_bind_value(field, &format!("&{value}"), output);
    }
}
fn generate_non_null_bind_value(field: &crate::ast::Field, value: &str, output: &mut String) {
    let bind_value = match field.field_type {
        FieldType::Int => {
            format!("rustorm::value::BindValue::I64(i64::from(*({value})))")
        }
        FieldType::String => {
            format!("rustorm::value::BindValue::String(({value}).clone())")
        }
        FieldType::Boolean => {
            format!("rustorm::value::BindValue::Boolean(*({value}))")
        }
        FieldType::Float => {
            format!("rustorm::value::BindValue::F64(*({value}))")
        }
        FieldType::DateTime => {
            format!("rustorm::value::BindValue::DateTime(({value}).into_inner())")
        }
        FieldType::Decimal => {
            format!("rustorm::value::BindValue::Decimal(({value}).into_inner())")
        }
        FieldType::Json => {
            format!("rustorm::value::BindValue::Json(({value}).into_inner())")
        }
        FieldType::Model(_) => unreachable!("model fields are excluded"),
    };

    output.push_str(&bind_value);
}

fn generate_relation_key(model: &Model, output: &mut String) {
    output.push_str(&format!("impl RelationKey for {}Model {{\n", model.name));

    output.push_str("    fn relation_key(&self, column: Column) -> Option<i64> {\n");

    output.push_str("        match column.name() {\n");

    for field in &model.fields {
        if !matches!(field.field_type, FieldType::Int) || field.is_array {
            continue;
        }

        let column = column_name(field);

        if field.nullable {
            output.push_str(&format!(
                "            \"{}\" => self.{}.map(|value| value as i64),\n",
                column,
                field_identifier(field)
            ));
        } else {
            output.push_str(&format!(
                "            \"{}\" => Some(self.{} as i64),\n",
                column,
                field_identifier(field)
            ));
        }
    }

    output.push_str("            _ => None,\n");
    output.push_str("        }\n");
    output.push_str("    }\n");
    output.push_str("}\n\n");
}

fn generate_relations_for_model(
    model: &Model,
    relations: &[ResolvedRelation],
    output: &mut String,
) {
    for relation in relations {
        if relation.source_model != model.name {
            continue;
        }

        match relation.kind {
            RelationKind::OneToMany => {
                output.push_str(&format!(
                    "impl RelationLoader<{}Model> for {}Model {{\n",
                    relation.target_model, model.name
                ));

                output.push_str(&format!(
                    "    fn load_relation(&mut self, related: Vec<{}Model>) {{\n",
                    relation.target_model
                ));

                output.push_str(&format!(
                    "        self.{} = related;\n",
                    rust_identifier(&relation.field_name)
                ));

                output.push_str("    }\n");
                output.push_str("}\n\n");
            }

            RelationKind::ManyToOne | RelationKind::OneToOne => {
                output.push_str(&format!(
                    "impl SingleRelationLoader<Arc<{}Model>> for {}Model {{\n",
                    relation.target_model, model.name
                ));

                output.push_str(&format!(
                    "    fn load_relation(&mut self, related: Option<Arc<{}Model>>) {{\n",
                    relation.target_model
                ));

                output.push_str(&format!(
                    "        self.{} = related;\n",
                    rust_identifier(&relation.field_name)
                ));

                output.push_str("    }\n");
                output.push_str("}\n\n");
            }
            RelationKind::ManyToMany => {
                output.push_str(&format!(
                    "impl RelationLoader<Arc<{}Model>> for {}Model {{\n",
                    relation.target_model, model.name
                ));

                output.push_str(&format!(
                    "    fn load_relation(&mut self, related: Vec<Arc<{}Model>>) {{\n",
                    relation.target_model
                ));

                output.push_str(&format!(
                    "        self.{} = related;\n",
                    rust_identifier(&relation.field_name)
                ));

                output.push_str("    }\n");
                output.push_str("}\n\n");
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum RelationKind {
    OneToMany,
    ManyToOne,
    OneToOne,
    ManyToMany,
}

#[derive(Debug, Clone, PartialEq)]
struct ResolvedRelation {
    source_model: String,
    field_name: String,
    target_model: String,
    source_field: String,
    target_field: String,
    kind: RelationKind,
    pivot_table: Option<String>,
    pivot_from: Option<String>,
    pivot_to: Option<String>,
}

fn resolve_relations(schema: &Schema) -> Vec<ResolvedRelation> {
    let mut relations = Vec::new();

    for model in &schema.models {
        for field in &model.fields {
            let FieldType::Model(target_model) = &field.field_type else {
                continue;
            };

            let Some(relation) = field
                .attributes
                .iter()
                .find_map(|attribute| match attribute {
                    FieldAttribute::Relation(relation) => Some(relation),
                    _ => None,
                })
            else {
                continue;
            };

            let (kind, source_field, target_field) = if relation.through.is_some() {
                let source_field = model
                    .fields
                    .iter()
                    .find(|field| {
                        field
                            .attributes
                            .iter()
                            .any(|attribute| matches!(attribute, FieldAttribute::Id))
                    })
                    .map(|field| field.name.clone());

                let target = schema
                    .models
                    .iter()
                    .find(|model| model.name == *target_model);

                let target_field = target.and_then(|target_model| {
                    target_model
                        .fields
                        .iter()
                        .find(|field| {
                            field
                                .attributes
                                .iter()
                                .any(|attribute| matches!(attribute, FieldAttribute::Id))
                        })
                        .map(|field| field.name.clone())
                });

                let (Some(source_field), Some(target_field)) = (source_field, target_field) else {
                    continue;
                };

                (RelationKind::ManyToMany, source_field, target_field)
            } else {
                if relation.fields.len() != 1 || relation.references.len() != 1 {
                    continue;
                }

                (
                    RelationKind::ManyToOne,
                    relation.fields[0].clone(),
                    relation.references[0].clone(),
                )
            };

            relations.push(ResolvedRelation {
                source_model: model.name.clone(),
                field_name: field.name.clone(),
                target_model: target_model.clone(),
                source_field,
                target_field,
                kind,
                pivot_table: relation.through.clone(),
                pivot_from: relation.pivot_from.clone(),
                pivot_to: relation.pivot_to.clone(),
            });
        }
    }

    let mut reverse_relations = Vec::new();

    for relation in &relations {
        // ✅ FIX 1: Skip reverse generation for M2M — both sides are explicitly defined
        if matches!(relation.kind, RelationKind::ManyToMany) {
            continue;
        }

        let Some(target_model) = schema
            .models
            .iter()
            .find(|model| model.name == relation.target_model)
        else {
            continue;
        };

        for field in &target_model.fields {
            let FieldType::Model(referenced_model) = &field.field_type else {
                continue;
            };

            if referenced_model != &relation.source_model {
                continue;
            }

            // ✅ FIX 2: Skip if target model already has an explicit relation back
            // This prevents duplicate constants when both sides define the relation
            let already_has_explicit_back_relation = relations.iter().any(|r| {
                r.source_model == relation.target_model
                    && r.target_model == relation.source_model
                    && r.field_name == field.name
            });

            if already_has_explicit_back_relation {
                continue;
            }

            let kind = if field.is_array {
                RelationKind::OneToMany
            } else {
                RelationKind::OneToOne
            };

            reverse_relations.push(ResolvedRelation {
                source_model: relation.target_model.clone(),
                field_name: field.name.clone(),
                target_model: relation.source_model.clone(),
                source_field: relation.target_field.clone(),
                target_field: relation.source_field.clone(),
                kind,
                pivot_table: None,
                pivot_from: None,
                pivot_to: None,
            });
        }
    }

    relations.extend(reverse_relations);

    relations
}

fn relation_model_type(field: &crate::ast::Field, relation: Option<&ResolvedRelation>) -> String {
    let FieldType::Model(model) = &field.field_type else {
        unreachable!("relation_model_type called for non-model field");
    };
    if let Some(relation) = relation
        && relation.kind == RelationKind::ManyToMany
    {
        return format!("Vec<Arc<{model}Model>>");
    }

    if field.is_array {
        format!("Vec<{model}Model>")
    } else {
        format!("Option<Arc<{model}Model>>")
    }
}

fn rust_type(field_type: &FieldType, nullable: bool, is_array: bool) -> String {
    let base_type = match field_type {
        FieldType::Int => "i32".to_string(),
        FieldType::String => "String".to_string(),
        FieldType::Boolean => "bool".to_string(),
        FieldType::Float => "f64".to_string(),
        FieldType::DateTime => "rustorm::DateTime".to_string(),
        FieldType::Decimal => "rustorm::Decimal".to_string(),
        FieldType::Json => "rustorm::JsonValue".to_string(),
        FieldType::Model(name) => format!("{name}Model"),
    };

    let base_type = if is_array {
        format!("Vec<{base_type}>")
    } else {
        base_type
    };

    if nullable {
        format!("Option<{base_type}>")
    } else {
        base_type
    }
}
fn field_identifier(field: &crate::ast::Field) -> String {
    rust_identifier(&field.name)
}

/// Generate modular entity files (per-model folders)
pub fn generate_modular(schema: &Schema) -> Result<HashMap<String, String>, GenerateError> {
    let relations = resolve_relations(schema);
    let mut files: HashMap<String, String> = HashMap::new();

    // 1. Generate top-level mod.rs
    let mut mod_rs = String::from("// Auto-generated by Zyvor CLI — DO NOT EDIT\n\n");

    for model in &schema.models {
        let module_name = to_snake_case(&model.name);
        mod_rs.push_str(&format!("pub mod {};\n", module_name));
    }

    mod_rs.push_str("\n// Convenience re-exports\n");
    for model in &schema.models {
        let module_name = to_snake_case(&model.name);
        let struct_name = &model.name;
        // ✅ Naya — Entity + Model from mod.rs, Types from types.rs
        mod_rs.push_str(&format!(
            "pub use {}::{{{}, {}Model}};\n",
            module_name, struct_name, struct_name
        ));
        mod_rs.push_str(&format!(
            "pub use {}::types::{{{}Create, {}Update}};\n",
            module_name, struct_name, struct_name
        ));
    }

    files.insert("mod.rs".to_string(), mod_rs);

    // 2. Generate per-model files
    for model in &schema.models {
        let module_name = to_snake_case(&model.name);

        // ✅ FIX 1: Pass &relations instead of schema
        // ✅ Naya — types module declare karo
        let mut model_mod = String::from("pub mod types;\n\n");
        generate_model_entity(model, &relations, &mut model_mod)?;
        files.insert(format!("{}/mod.rs", module_name), model_mod);

        // Generate types.rs for this model
        // ✅ Naya — Entity import add karo
        let mut model_types = String::new();
        model_types.push_str("use serde::{Serialize, Deserialize};\n");
        model_types.push_str("use rustorm::value::BindValue;\n");
        model_types.push_str(&format!("use super::{};\n\n", model.name));
        generate_create_struct(model, &mut model_types);
        generate_insert_data(model, &mut model_types);
        generate_update_struct(model, &mut model_types);
        generate_update_data(model, &mut model_types);
        files.insert(format!("{}/types.rs", module_name), model_types);
    }

    Ok(files)
}

/// Write modular entities to disk
pub fn write_modular_entities<P: AsRef<Path>>(
    schema: &Schema,
    output_dir: P,
) -> Result<(), String> {
    let files = generate_modular(schema).map_err(|e| format!("{:?}", e))?;
    let base = output_dir.as_ref();

    // Clean old generated files
    if base.exists() {
        fs::remove_dir_all(base).map_err(|e| format!("Failed to clean output dir: {}", e))?;
    }

    // ✅ FIX 2: Use &files instead of files (avoid move)
    for (path, content) in &files {
        let full_path = base.join(path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create dir {:?}: {}", parent, e))?;
        }
        fs::write(&full_path, content)
            .map_err(|e| format!("Failed to write {:?}: {}", full_path, e))?;
    }

    println!("✅ Generated {} modular files in {:?}", files.len(), base);
    Ok(())
}

/// Helper: Convert PascalCase to snake_case
fn to_snake_case(s: &str) -> String {
    let mut result = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            result.push('_');
        }
        result.push(c.to_lowercase().next().unwrap());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        DefaultValue, Field, FieldAttribute, FieldType, Model, ModelAttribute, RelationAttribute,
        Schema,
    };

    #[test]
    fn generates_basic_entity() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");

        assert!(user_mod.contains("pub struct UserModel"));
        assert!(user_mod.contains("pub id: i32"));
        assert!(user_mod.contains("pub name: String"));
        assert!(user_mod.contains("pub struct User;"));
        assert!(user_mod.contains("impl Entity for User"));
        assert!(user_mod.contains("const TABLE: &'static str = \"users\""));
        assert!(user_mod.contains("Field<Self, i32>"));
        assert!(user_mod.contains("Field<Self, String>"));
    }

    #[test]
    fn generates_scalar_rust_types() {
        let schema = Schema {
            models: vec![Model {
                name: "Example".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "active".to_string(),
                        field_type: FieldType::Boolean,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "score".to_string(),
                        field_type: FieldType::Float,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "createdAt".to_string(),
                        field_type: FieldType::DateTime,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "price".to_string(),
                        field_type: FieldType::Decimal,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "metadata".to_string(),
                        field_type: FieldType::Json,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let example_mod = files
            .get("example/mod.rs")
            .expect("example/mod.rs should exist");

        assert!(example_mod.contains("pub id: i32"));
        assert!(example_mod.contains("pub name: String"));
        assert!(example_mod.contains("pub active: bool"));
        assert!(example_mod.contains("pub score: f64"));
        assert!(example_mod.contains("pub created_at: rustorm::DateTime"));
        assert!(example_mod.contains("pub price: rustorm::Decimal"));
        assert!(example_mod.contains("pub metadata: rustorm::JsonValue"));
    }

    #[test]
    fn generates_nullable_rust_types() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "age".to_string(),
                        field_type: FieldType::Int,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "active".to_string(),
                        field_type: FieldType::Boolean,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "score".to_string(),
                        field_type: FieldType::Float,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("pub name: Option<String>"));
        assert!(user_mod.contains("pub age: Option<i32>"));
        assert!(user_mod.contains("pub active: Option<bool>"));
        assert!(user_mod.contains("pub score: Option<f64>"));
    }

    #[test]
    fn generates_array_rust_types() {
        assert_eq!(rust_type(&FieldType::String, false, true), "Vec<String>");

        assert_eq!(rust_type(&FieldType::Int, false, true), "Vec<i32>");

        assert_eq!(rust_type(&FieldType::Boolean, false, true), "Vec<bool>");

        assert_eq!(rust_type(&FieldType::Float, false, true), "Vec<f64>");
    }
    #[test]
    fn generates_nullable_array_rust_types() {
        assert_eq!(
            rust_type(&FieldType::String, true, true),
            "Option<Vec<String>>"
        );

        assert_eq!(rust_type(&FieldType::Int, true, true), "Option<Vec<i32>>");
    }

    #[test]
    fn uses_map_attribute_for_table_and_column() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![Field {
                    name: "firstName".to_string(),
                    field_type: FieldType::String,
                    nullable: false,
                    is_array: false,
                    attributes: vec![FieldAttribute::Map("first_name".to_string())],
                }],
                attributes: vec![ModelAttribute::Map("users_table".to_string())],
            }],
        };

        // ✅ Naya
        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("users_table"));
        assert!(user_mod.contains("Column::new(\"first_name\")"));
        assert!(user_mod.contains("Field::new(\"first_name\")"));
    }

    #[test]
    fn resolves_one_to_many_and_many_to_one_relations() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "posts".to_string(),
                            field_type: FieldType::Model("Post".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Post".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userId".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                        Field {
                            name: "user".to_string(),
                            field_type: FieldType::Model("User".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Relation(
                                crate::ast::RelationAttribute {
                                    name: None,
                                    fields: vec!["userId".to_string()],
                                    references: vec!["id".to_string()],
                                    through: None,
                                    pivot_from: None,
                                    pivot_to: None,
                                    on_delete: None,
                                },
                            )],
                        },
                    ],
                    attributes: vec![],
                },
            ],
        };

        let relations = resolve_relations(&schema);

        assert!(relations.contains(&ResolvedRelation {
            source_model: "User".to_string(),
            field_name: "posts".to_string(),
            target_model: "Post".to_string(),
            source_field: "id".to_string(),
            target_field: "userId".to_string(),
            kind: RelationKind::OneToMany,
            pivot_table: None,
            pivot_from: None,
            pivot_to: None,
        }));

        assert!(relations.contains(&ResolvedRelation {
            source_model: "Post".to_string(),
            field_name: "user".to_string(),
            target_model: "User".to_string(),
            source_field: "userId".to_string(),
            target_field: "id".to_string(),
            kind: RelationKind::ManyToOne,
            pivot_table: None,
            pivot_from: None,
            pivot_to: None,
        }));
    }

    #[test]
    fn generates_one_to_many_and_many_to_one_relations() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "posts".to_string(),
                            field_type: FieldType::Model("Post".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Post".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userId".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                        Field {
                            name: "user".to_string(),
                            field_type: FieldType::Model("User".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Relation(
                                crate::ast::RelationAttribute {
                                    name: None,
                                    fields: vec!["userId".to_string()],
                                    references: vec!["id".to_string()],
                                    through: None,
                                    pivot_from: None,
                                    pivot_to: None,
                                    on_delete: None,
                                },
                            )],
                        },
                    ],
                    attributes: vec![],
                },
            ],
        };

        // ✅ Naya
        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        let post_mod = files.get("post/mod.rs").expect("post/mod.rs should exist");

        // User.posts
        assert!(user_mod.contains("pub posts: Vec<PostModel>"));
        assert!(user_mod.contains("impl RelationLoader<PostModel> for UserModel"));
        assert!(user_mod.contains("self.posts = related;"));
        assert!(user_mod.contains(
            "pub const posts: Relation<Self, Post> = Relation::new(Self::id, Post::user_id);"
        ));

        // Post.user
        assert!(post_mod.contains("pub user: Option<Arc<UserModel>>"));
        assert!(post_mod.contains("impl SingleRelationLoader<Arc<UserModel>> for PostModel"));
        assert!(post_mod.contains("self.user = related;"));
        assert!(post_mod.contains(
    "pub const user: Relation<Self, User, ManyToOne> = Relation::new(Self::user_id, User::id);"
));
    }
    #[test]
    fn generates_relation_key() {
        let schema = Schema {
            models: vec![Model {
                name: "Post".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "userId".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Map("user_id".to_string())],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let post_mod = files.get("post/mod.rs").expect("post/mod.rs should exist");
        assert!(post_mod.contains("impl RelationKey for PostModel"));
        assert!(post_mod.contains("fn relation_key(&self, column: Column) -> Option<i64>"));
        assert!(post_mod.contains(r#""id" => Some(self.id as i64)"#));
        assert!(post_mod.contains(r#""user_id" => Some(self.user_id as i64)"#));
        assert!(post_mod.contains("_ => None"));
    }
    #[test]
    fn generates_one_to_one_relation() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "profile".to_string(),
                            field_type: FieldType::Model("Profile".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Profile".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userId".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                        Field {
                            name: "user".to_string(),
                            field_type: FieldType::Model("User".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Relation(
                                crate::ast::RelationAttribute {
                                    name: None,
                                    fields: vec!["userId".to_string()],
                                    references: vec!["id".to_string()],
                                    through: None,
                                    pivot_from: None,
                                    pivot_to: None,
                                    on_delete: None,
                                },
                            )],
                        },
                    ],
                    attributes: vec![],
                },
            ],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("pub profile: Option<Arc<ProfileModel>>"));
        assert!(user_mod.contains(
            "pub const profile: Relation<Self, Profile, OneToOne> = \
                Relation::new(Self::id, Profile::user_id);"
        ));
        assert!(user_mod.contains("impl SingleRelationLoader<Arc<ProfileModel>> for UserModel"));
        assert!(user_mod.contains("self.profile = related;"));
    }
    #[test]
    fn resolves_many_to_many_relation() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "roles".to_string(),
                            field_type: FieldType::Model("Role".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![FieldAttribute::Relation(
                                crate::ast::RelationAttribute {
                                    name: Some("UserRoles".to_string()),
                                    fields: vec![],
                                    references: vec![],
                                    through: Some("user_roles".to_string()),
                                    pivot_from: Some("user_id".to_string()),
                                    pivot_to: Some("role_id".to_string()),
                                    on_delete: None,
                                },
                            )],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Role".to_string(),
                    fields: vec![Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    }],
                    attributes: vec![],
                },
            ],
        };

        let relations = resolve_relations(&schema);
        dbg!(&relations);

        assert!(relations.contains(&ResolvedRelation {
            source_model: "User".to_string(),
            field_name: "roles".to_string(),
            target_model: "Role".to_string(),
            source_field: "id".to_string(),
            target_field: "id".to_string(),
            kind: RelationKind::ManyToMany,
            pivot_table: Some("user_roles".to_string()),
            pivot_from: Some("user_id".to_string()),
            pivot_to: Some("role_id".to_string()),
        }));
    }
    #[test]
    fn generates_many_to_many_relation() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "roles".to_string(),
                            field_type: FieldType::Model("Role".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![FieldAttribute::Relation(RelationAttribute {
                                name: Some("UserRoles".to_string()),
                                fields: vec![],
                                references: vec![],
                                through: Some("user_roles".to_string()),
                                pivot_from: Some("user_id".to_string()),
                                pivot_to: Some("role_id".to_string()),
                                on_delete: None,
                            })],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Role".to_string(),
                    fields: vec![Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    }],
                    attributes: vec![],
                },
            ],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("pub roles: Vec<Arc<RoleModel>>"));
        assert!(user_mod.contains("impl RelationLoader<Arc<RoleModel>> for UserModel"));
        assert!(user_mod.contains("self.roles = related;"));
        assert!(user_mod.contains("pub const roles: Relation<Self, Role, ManyToMany> ="));
        assert!(user_mod.contains("Relation::<Self, Role, ManyToMany>::many_to_many("));
        assert!(user_mod.contains("Self::id"));
        assert!(user_mod.contains("Role::id"));
        assert!(user_mod.contains("\"user_roles\""));
        assert!(user_mod.contains("Column::new(\"user_id\")"));
        assert!(user_mod.contains("Column::new(\"role_id\")"));
    }
    #[test]
    fn generates_create_struct() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![
                            FieldAttribute::Id,
                            FieldAttribute::Default(crate::ast::DefaultValue::AutoIncrement),
                        ],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "email".to_string(),
                        field_type: FieldType::String,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_types = files
            .get("user/types.rs")
            .expect("user/types.rs should exist");
        assert!(user_types.contains("pub struct UserCreate {"));
        let create_start = user_types
            .find("pub struct UserCreate")
            .expect("UserCreate should be generated");
        let create_end = user_types[create_start..]
            .find("\n}\n")
            .map(|offset| create_start + offset + 3)
            .expect("UserCreate should close");
        let create_section = &user_types[create_start..create_end];
        assert!(create_section.contains("pub name: String,"));
        assert!(create_section.contains("pub email: Option<String>,"));
        assert!(!create_section.contains("pub id: i32"));
    }
    #[test]
    fn generates_insert_data() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "age".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "email".to_string(),
                        field_type: FieldType::String,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "active".to_string(),
                        field_type: FieldType::Boolean,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "score".to_string(),
                        field_type: FieldType::Float,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_types = files
            .get("user/types.rs")
            .expect("user/types.rs should exist");
        assert!(user_types.contains("impl rustorm::executor::InsertData<User> for UserCreate"));
        assert!(user_types.contains("&[\"name\", \"age\", \"email\", \"active\", \"score\"]"));
        assert!(user_types.contains("rustorm::value::BindValue::String((&self.name).clone())"));
        assert!(user_types.contains("rustorm::value::BindValue::I64(i64::from(*(&self.age)))"));
        assert!(user_types.contains("rustorm::value::BindValue::Null"));
        assert!(user_types.contains("rustorm::value::BindValue::Boolean(*(&self.active))"));
        assert!(user_types.contains("rustorm::value::BindValue::F64(*(&self.score))"));
        let insert_start = user_types
            .find("impl rustorm::executor::InsertData<User> for UserCreate")
            .expect("InsertData should exist");
        let insert_end = user_types[insert_start..]
            .find("\n}\n")
            .map(|offset| insert_start + offset + 3)
            .expect("InsertData should close");
        let insert_section = &user_types[insert_start..insert_end];
        assert!(insert_section.contains("&[\"name\", \"age\", \"email\", \"active\", \"score\"]"));
        assert!(!insert_section.contains("&[\"id\""));
        println!("{user_types}");
    }
    #[test]
    fn rejects_scalar_array_fields_for_crud_generation() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    crate::ast::Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    crate::ast::Field {
                        name: "tags".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: true,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let result = generate_modular(&schema);

        assert_eq!(
            result,
            Err(GenerateError::UnsupportedArrayField {
                model: "User".to_string(),
                field: "tags".to_string(),
            })
        );
    }
    #[test]
    fn generates_update_data() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "age".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "email".to_string(),
                        field_type: FieldType::String,
                        nullable: true,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "active".to_string(),
                        field_type: FieldType::Boolean,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_types = files
            .get("user/types.rs")
            .expect("user/types.rs should exist");
        println!("{user_types}");
        assert!(user_types.contains("pub struct UserUpdate {"));
        assert!(user_types.contains("pub name: Option<String>,"));
        assert!(user_types.contains("pub age: Option<i32>,"));
        assert!(user_types.contains("pub email: Option<Option<String>>,"));
        assert!(user_types.contains("pub active: Option<bool>,"));
        assert!(user_types.contains("impl rustorm::executor::UpdateData<User> for UserUpdate"));
        assert!(user_types.contains("if self.name.is_some()"));
        assert!(user_types.contains("if self.email.is_some()"));
        assert!(user_types.contains("rustorm::value::BindValue::Null"));
    }
    #[test]
    fn generates_snake_case_relation_loader_for_camel_case_field() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userPosts".to_string(),
                            field_type: FieldType::Model("Post".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Post".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userId".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                        Field {
                            name: "user".to_string(),
                            field_type: FieldType::Model("User".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Relation(RelationAttribute {
                                name: None,
                                fields: vec!["userId".to_string()],
                                references: vec!["id".to_string()],
                                through: None,
                                pivot_from: None,
                                pivot_to: None,
                                on_delete: None,
                            })],
                        },
                    ],
                    attributes: vec![],
                },
            ],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("pub user_posts: Vec<PostModel>"));
        assert!(user_mod.contains("self.user_posts = related;"));
        assert!(!user_mod.contains("self.userPosts = related;"));
    }
    #[test]
    fn generates_sqlx_rename_for_mapped_columns() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Id],
                    },
                    Field {
                        name: "bio".to_string(),
                        field_type: FieldType::String,
                        nullable: true,
                        is_array: false,
                        attributes: vec![FieldAttribute::Map("user_bio".to_string())],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");
        assert!(user_mod.contains("#[sqlx(rename = \"user_bio\")]"));
        assert!(user_mod.contains("pub bio: Option<String>"));
        let name_idx = user_mod.find("pub name: String").unwrap();
        let before_name = &user_mod[..name_idx];
        let last_lines = &before_name[before_name.rfind('\n').unwrap_or(0)..];
        assert!(!last_lines.contains("sqlx(rename"));
    }
    #[test]
    fn generates_serde_skip_for_back_references() {
        let schema = Schema {
            models: vec![
                Model {
                    name: "User".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "posts".to_string(),
                            field_type: FieldType::Model("Post".to_string()),
                            nullable: false,
                            is_array: true,
                            attributes: vec![],
                        },
                    ],
                    attributes: vec![],
                },
                Model {
                    name: "Post".to_string(),
                    fields: vec![
                        Field {
                            name: "id".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Id],
                        },
                        Field {
                            name: "userId".to_string(),
                            field_type: FieldType::Int,
                            nullable: false,
                            is_array: false,
                            attributes: vec![],
                        },
                        Field {
                            name: "user".to_string(),
                            field_type: FieldType::Model("User".to_string()),
                            nullable: false,
                            is_array: false,
                            attributes: vec![FieldAttribute::Relation(RelationAttribute {
                                name: None,
                                fields: vec!["userId".to_string()],
                                references: vec!["id".to_string()],
                                through: None,
                                pivot_from: None,
                                pivot_to: None,
                                on_delete: None,
                            })],
                        },
                    ],
                    attributes: vec![],
                },
            ],
        };

        // ✅ Naya
        let files = generate_modular(&schema).unwrap();
        let post_mod = files.get("post/mod.rs").expect("post/mod.rs should exist");
        let user_mod = files.get("user/mod.rs").expect("user/mod.rs should exist");

        // Post.user is back-reference → should have #[serde(skip)]
        let user_field_idx = post_mod.find("pub user: Option<Arc<UserModel>>").unwrap();
        let before_user = &post_mod[..user_field_idx];
        let lines_before: Vec<&str> = before_user.lines().rev().take(3).collect();
        let context = lines_before.join("\n");
        assert!(
            context.contains("#[serde(skip)]"),
            "Back-reference Post.user should have #[serde(skip)]. Context: {context}"
        );

        // User.posts is forward relation → should NOT have #[serde(skip)]
        let posts_field_idx = user_mod.find("pub posts: Vec<PostModel>").unwrap();
        let before_posts = &user_mod[..posts_field_idx];
        let lines_before_posts: Vec<&str> = before_posts.lines().rev().take(3).collect();
        let context_posts = lines_before_posts.join("\n");
        assert!(
            !context_posts.contains("#[serde(skip)]"),
            "Forward relation User.posts should NOT have #[serde(skip)]. Context: {context_posts}"
        );
    }
    #[test]
    fn excludes_default_now_fields_from_create_struct() {
        let schema = Schema {
            models: vec![Model {
                name: "User".to_string(),
                fields: vec![
                    Field {
                        name: "id".to_string(),
                        field_type: FieldType::Int,
                        nullable: false,
                        is_array: false,
                        attributes: vec![
                            FieldAttribute::Id,
                            FieldAttribute::Default(DefaultValue::AutoIncrement),
                        ],
                    },
                    Field {
                        name: "name".to_string(),
                        field_type: FieldType::String,
                        nullable: false,
                        is_array: false,
                        attributes: vec![],
                    },
                    Field {
                        name: "createdAt".to_string(),
                        field_type: FieldType::DateTime,
                        nullable: false,
                        is_array: false,
                        attributes: vec![FieldAttribute::Default(DefaultValue::Now)],
                    },
                ],
                attributes: vec![],
            }],
        };

        let files = generate_modular(&schema).unwrap();
        let user_types = files
            .get("user/types.rs")
            .expect("user/types.rs should exist");
        let create_start = user_types.find("pub struct UserCreate").unwrap();
        let create_end = user_types[create_start..].find("\n}\n").unwrap() + create_start + 3;
        let create_section = &user_types[create_start..create_end];
        assert!(create_section.contains("pub name: String"));
        assert!(
            !create_section.contains("created_at"),
            "createdAt with @default(now()) should be excluded from Create struct"
        );
        assert!(
            !create_section.contains("pub id"),
            "id with @id should be excluded from Create struct"
        );
    }
}
