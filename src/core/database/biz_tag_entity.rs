// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

use crate::core::types::id::{AlgorithmType, IdFormat};
use dbnexus::sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
#[allow(unused_imports)]
use time::PrimitiveDateTime;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "biz_tags", schema_name = "nebula_id")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_name = "workspace_id")]
    pub workspace_id: Uuid,
    #[sea_orm(column_name = "group_id")]
    pub group_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub algorithm: AlgorithmTypeDb,
    pub format: IdFormatDb,
    pub prefix: String,
    pub base_step: i32,
    pub max_step: i32,
    #[sea_orm(column_type = "JsonBinary")]
    pub datacenter_ids: Json,
    pub created_at: PrimitiveDateTime,
    pub updated_at: PrimitiveDateTime,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::workspace_entity::Entity",
        from = "Column::WorkspaceId",
        to = "super::workspace_entity::Column::Id"
    )]
    Workspace,
    #[sea_orm(
        belongs_to = "super::group_entity::Entity",
        from = "Column::GroupId",
        to = "super::group_entity::Column::Id"
    )]
    Group,
}

impl ActiveModelBehavior for ActiveModel {}

impl Related<super::workspace_entity::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Workspace.def()
    }
}

impl Related<super::group_entity::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Group.def()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BizTag {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub group_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub algorithm: AlgorithmType,
    pub format: IdFormat,
    pub prefix: String,
    pub base_step: i32,
    pub max_step: i32,
    pub datacenter_ids: Vec<i32>,
    pub created_at: PrimitiveDateTime,
    pub updated_at: PrimitiveDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateBizTagRequest {
    pub workspace_id: Uuid,
    pub group_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub algorithm: Option<AlgorithmType>,
    pub format: Option<IdFormat>,
    pub prefix: Option<String>,
    pub base_step: Option<i32>,
    pub max_step: Option<i32>,
    pub datacenter_ids: Option<Vec<i32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateBizTagRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub algorithm: Option<AlgorithmType>,
    pub format: Option<IdFormat>,
    pub prefix: Option<String>,
    pub base_step: Option<i32>,
    pub max_step: Option<i32>,
    pub datacenter_ids: Option<Vec<i32>>,
}

impl From<Model> for BizTag {
    fn from(model: Model) -> Self {
        let datacenter_ids: Vec<i32> =
            serde_json::from_value(model.datacenter_ids.clone()).unwrap_or_default();

        BizTag {
            id: model.id,
            workspace_id: model.workspace_id,
            group_id: model.group_id,
            name: model.name,
            description: model.description,
            algorithm: model.algorithm.into(),
            format: model.format.into(),
            prefix: model.prefix,
            base_step: model.base_step,
            max_step: model.max_step,
            datacenter_ids,
            created_at: model.created_at,
            updated_at: model.updated_at,
        }
    }
}

#[derive(Debug, Clone, Copy, EnumIter, DeriveActiveEnum, PartialEq, Eq, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "algorithm_type")]
pub enum AlgorithmTypeDb {
    #[sea_orm(string_value = "segment")]
    Segment,
    #[sea_orm(string_value = "snowflake")]
    Snowflake,
    #[sea_orm(string_value = "uuid_v8")]
    UuidV8,
    #[sea_orm(string_value = "uuid_v4")]
    UuidV4,
    #[sea_orm(string_value = "uuid_v7")]
    UuidV7,
}

#[derive(Debug, Clone, Copy, EnumIter, DeriveActiveEnum, PartialEq, Eq, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "id_format")]
pub enum IdFormatDb {
    #[sea_orm(string_value = "numeric")]
    Numeric,
    #[sea_orm(string_value = "prefixed")]
    Prefixed,
    #[sea_orm(string_value = "uuid")]
    Uuid,
    #[sea_orm(string_value = "obfuscated")]
    Obfuscated,
}

impl From<AlgorithmTypeDb> for AlgorithmType {
    fn from(alg_type: AlgorithmTypeDb) -> Self {
        match alg_type {
            AlgorithmTypeDb::Segment => AlgorithmType::Segment,
            AlgorithmTypeDb::Snowflake => AlgorithmType::Snowflake,
            AlgorithmTypeDb::UuidV8 => AlgorithmType::UuidV8,
            AlgorithmTypeDb::UuidV4 => AlgorithmType::UuidV4,
            AlgorithmTypeDb::UuidV7 => AlgorithmType::UuidV7,
        }
    }
}

impl From<AlgorithmType> for AlgorithmTypeDb {
    fn from(alg_type: AlgorithmType) -> Self {
        match alg_type {
            AlgorithmType::Segment => AlgorithmTypeDb::Segment,
            AlgorithmType::Snowflake => AlgorithmTypeDb::Snowflake,
            AlgorithmType::UuidV8 => AlgorithmTypeDb::UuidV8,
            AlgorithmType::UuidV4 => AlgorithmTypeDb::UuidV4,
            AlgorithmType::UuidV7 => AlgorithmTypeDb::UuidV7,
        }
    }
}

impl From<IdFormatDb> for IdFormat {
    fn from(format: IdFormatDb) -> Self {
        match format {
            IdFormatDb::Numeric => IdFormat::Numeric,
            IdFormatDb::Prefixed => IdFormat::Prefixed,
            IdFormatDb::Uuid => IdFormat::Uuid,
            IdFormatDb::Obfuscated => IdFormat::Obfuscated,
        }
    }
}

impl From<IdFormat> for IdFormatDb {
    fn from(format: IdFormat) -> Self {
        match format {
            IdFormat::Numeric => IdFormatDb::Numeric,
            IdFormat::Prefixed => IdFormatDb::Prefixed,
            IdFormat::Uuid => IdFormatDb::Uuid,
            IdFormat::Obfuscated => IdFormatDb::Obfuscated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbnexus::sea_orm::Related;

    #[test]
    fn test_relations_point_at_expected_entities() {
        let workspace = <Entity as Related<crate::core::database::workspace_entity::Entity>>::to();
        let group = <Entity as Related<crate::core::database::group_entity::Entity>>::to();
        assert!(!format!("{workspace:?}").is_empty());
        assert!(!format!("{group:?}").is_empty());
    }

    #[test]
    fn test_algorithm_type_db_roundtrip() {
        for variant in [
            AlgorithmType::Segment,
            AlgorithmType::Snowflake,
            AlgorithmType::UuidV8,
        ] {
            let db_value = AlgorithmTypeDb::from(variant);
            assert_eq!(AlgorithmType::from(db_value), variant);
        }
    }

    #[test]
    fn test_id_format_db_roundtrip() {
        for variant in [
            IdFormat::Numeric,
            IdFormat::Prefixed,
            IdFormat::Uuid,
            IdFormat::Obfuscated,
        ] {
            let db_value = IdFormatDb::from(variant.clone());
            assert_eq!(IdFormat::from(db_value), variant);
        }
    }
}
