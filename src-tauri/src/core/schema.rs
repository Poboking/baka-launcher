//! 持久化 schema 与迁移。
//!
//! 纪律：迁移只做**加字段 / 改形状**，不猜业务；不能证明安全的字段一律保留原值。
//! 读路径 fail-closed：版本高于本机支持直接报错，不允许当空库继续。

use std::fmt;

use serde_json::{json, Map, Value};

/// 注册表、批准表、运行锁共用的结构版本。
pub const SCHEMA_VERSION: u32 = 2;
/// 实例清单的结构版本（与注册表独立演进）。
pub const INSTANCE_SCHEMA_VERSION: u32 = 2;
/// 基座清单的结构版本。
pub const BASE_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    MissingVersion,
    Unsupported(u32),
    Malformed(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingVersion => write!(f, "缺少 schemaVersion"),
            Self::Unsupported(version) => write!(f, "schemaVersion={version} 高于本机支持"),
            Self::Malformed(detail) => write!(f, "schema 形状不合法：{detail}"),
        }
    }
}

impl std::error::Error for SchemaError {}

fn as_object(value: Value, what: &str) -> Result<Map<String, Value>, SchemaError> {
    match value {
        Value::Object(map) => Ok(map),
        other => Err(SchemaError::Malformed(format!(
            "{what} 顶层应为对象，实际是 {}",
            match other {
                Value::Null => "null",
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            }
        ))),
    }
}

fn read_version(map: &Map<String, Value>) -> Result<u32, SchemaError> {
    let raw = map
        .get("schemaVersion")
        .ok_or(SchemaError::MissingVersion)?;
    let number = raw
        .as_u64()
        .ok_or_else(|| SchemaError::Malformed("schemaVersion 应为正整数".to_string()))?;
    u32::try_from(number)
        .map_err(|_| SchemaError::Malformed(format!("schemaVersion={number} 超出 u32")))
}

fn reject_too_new(version: u32, supported: u32) -> Result<(), SchemaError> {
    if version > supported {
        Err(SchemaError::Unsupported(version))
    } else {
        Ok(())
    }
}

/// v1 注册表 → v2。注册表只存索引，结构不拆；保留未知字段供后续版本消费。
pub fn migrate_registry(value: Value) -> Result<Value, SchemaError> {
    let mut map = as_object(value, "实例注册表")?;
    let from = read_version(&map)?;
    reject_too_new(from, SCHEMA_VERSION)?;
    if from == 0 {
        return Err(SchemaError::Malformed("schemaVersion 不能为 0".to_string()));
    }
    if !map.get("instances").is_some_and(Value::is_array) {
        return Err(SchemaError::Malformed(
            "registry.instances 应为数组".to_string(),
        ));
    }
    map.entry("rev")
        .or_insert_with(|| Value::Number(0u64.into()));
    map.insert("schemaVersion".to_string(), json!(SCHEMA_VERSION));
    Ok(Value::Object(map))
}

/// v1 基座 → v2。P1 只接受 `schemaVersion=2`；P0 没有旧基座，此处是未来升级的入口。
pub fn migrate_base(value: Value) -> Result<Value, SchemaError> {
    let mut map = as_object(value, "游戏基座")?;
    let from = read_version(&map)?;
    reject_too_new(from, BASE_SCHEMA_VERSION)?;
    if from == 0 {
        return Err(SchemaError::Malformed("schemaVersion 不能为 0".to_string()));
    }
    match map.get("id") {
        Some(Value::String(id)) if !id.is_empty() => {}
        _ => return Err(SchemaError::Malformed("base.id 应为非空字符串".to_string())),
    }
    match map.get("gameId") {
        Some(Value::String(id)) if !id.is_empty() => {}
        _ => {
            return Err(SchemaError::Malformed(
                "base.gameId 应为非空字符串".to_string(),
            ))
        }
    }
    map.entry("identity").or_insert_with(|| json!(""));
    map.entry("version").or_insert_with(|| json!("imported"));
    map.entry("source")
        .or_insert_with(|| json!({ "kind": "import", "url": null }));
    map.insert("schemaVersion".to_string(), json!(BASE_SCHEMA_VERSION));
    Ok(Value::Object(map))
}

/// v1 实例 → v2。
///
/// - `runtimeId` → `runtime { id, version, channel }`，删除旧字段；
/// - 补 `baseId=null`、空 `content`；
/// - `overlayMode` / `savePolicy` 默认 `legacy`，不把旧实例谎报成 hardlink。
pub fn migrate_instance(value: Value) -> Result<Value, SchemaError> {
    let mut map = as_object(value, "实例清单")?;
    let from = read_version(&map)?;
    reject_too_new(from, INSTANCE_SCHEMA_VERSION)?;
    if from == 0 {
        return Err(SchemaError::Malformed("schemaVersion 不能为 0".to_string()));
    }

    match map.get("id") {
        Some(Value::String(id)) if !id.is_empty() => {}
        _ => {
            return Err(SchemaError::Malformed(
                "instance.id 应为非空字符串".to_string(),
            ))
        }
    }

    // 只在缺 runtime 时消费旧 runtimeId；两者都在时以新字段为准。
    let legacy_runtime_id = map.remove("runtimeId");
    if !map.contains_key("runtime") || map.get("runtime") == Some(&Value::Null) {
        match legacy_runtime_id {
            Some(Value::String(id)) if !id.is_empty() => {
                map.insert(
                    "runtime".to_string(),
                    json!({ "id": id, "version": "", "channel": "bundled" }),
                );
            }
            _ => {
                map.insert("runtime".to_string(), Value::Null);
            }
        }
    }
    // 旧字段已折叠进 runtime，不再落盘。
    map.remove("runtimeId");

    if !map.contains_key("baseId") {
        map.insert("baseId".to_string(), Value::Null);
    } else if !matches!(
        map.get("baseId"),
        Some(Value::Null) | Some(Value::String(_))
    ) {
        return Err(SchemaError::Malformed(
            "instance.baseId 应为字符串或 null".to_string(),
        ));
    }

    let content = map.remove("content").unwrap_or(Value::Null);
    let mut content = match content {
        Value::Object(content) => content,
        Value::Null => Map::new(),
        _ => {
            return Err(SchemaError::Malformed(
                "instance.content 应为对象".to_string(),
            ))
        }
    };
    content
        .entry("packages")
        .or_insert_with(|| Value::Array(Vec::new()));
    content
        .entry("loadOrder")
        .or_insert_with(|| Value::Array(Vec::new()));
    map.insert("content".to_string(), Value::Object(content));

    map.entry("overlayMode").or_insert_with(|| json!("legacy"));
    map.entry("savePolicy").or_insert_with(|| json!("legacy"));
    map.insert("schemaVersion".to_string(), json!(INSTANCE_SCHEMA_VERSION));
    Ok(Value::Object(map))
}

/// 批准表 v1 → v2。形状不变，只补缺省数组并盖版本。
pub fn migrate_approvals(value: Value) -> Result<Value, SchemaError> {
    let mut map = as_object(value, "启动器批准表")?;
    let from = read_version(&map)?;
    reject_too_new(from, SCHEMA_VERSION)?;
    if from == 0 {
        return Err(SchemaError::Malformed("schemaVersion 不能为 0".to_string()));
    }
    map.entry("sourceRoots")
        .or_insert_with(|| Value::Array(Vec::new()));
    map.entry("writeRoots")
        .or_insert_with(|| Value::Array(Vec::new()));
    map.insert("schemaVersion".to_string(), json!(SCHEMA_VERSION));
    Ok(Value::Object(map))
}

/// 运行锁 v1 → v2。锁是短生命周期文件，结构不变；版本只用于 fail-closed。
pub fn migrate_lock(value: Value) -> Result<Value, SchemaError> {
    let mut map = as_object(value, "运行锁")?;
    let from = read_version(&map)?;
    reject_too_new(from, SCHEMA_VERSION)?;
    if from == 0 {
        return Err(SchemaError::Malformed("schemaVersion 不能为 0".to_string()));
    }
    map.insert("schemaVersion".to_string(), json!(SCHEMA_VERSION));
    Ok(Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v1_instance() -> Value {
        json!({
            "schemaVersion": 1,
            "id": "inst_1",
            "name": "eraTW",
            "adapterId": "eratw",
            "gameId": "eratw",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "sourceRoot": "D:\\Game\\eratw",
            "isolation": "shared",
            "state": "ready",
            "executable": {
                "relativePath": "Emuera.exe",
                "args": [],
                "env": {},
                "windowMode": "auto"
            },
            "runtimeId": "emuera"
        })
    }

    #[test]
    fn instance_v1_migrates_contract_fields_and_drops_legacy_runtime_id() {
        let migrated = migrate_instance(v1_instance()).expect("v1 必须可迁移");
        assert_eq!(migrated["schemaVersion"], 2);
        assert_eq!(migrated["baseId"], Value::Null);
        assert_eq!(
            migrated["runtime"],
            json!({ "id": "emuera", "version": "", "channel": "bundled" })
        );
        assert_eq!(
            migrated["content"],
            json!({ "packages": [], "loadOrder": [] })
        );
        assert_eq!(migrated["overlayMode"], "legacy");
        assert_eq!(migrated["savePolicy"], "legacy");
        assert!(migrated.get("runtimeId").is_none());
    }

    #[test]
    fn instance_migration_is_idempotent() {
        let once = migrate_instance(v1_instance()).expect("第一次迁移");
        let twice = migrate_instance(once.clone()).expect("第二次迁移");
        assert_eq!(once, twice);
    }

    #[test]
    fn registry_v1_migrates_and_keeps_entries() {
        let migrated = migrate_registry(json!({
            "schemaVersion": 1,
            "rev": 7,
            "instances": [{ "id": "inst_1", "name": "eraTW" }]
        }))
        .expect("注册表 v1 必须可迁移");
        assert_eq!(migrated["schemaVersion"], 2);
        assert_eq!(migrated["rev"], 7);
        assert_eq!(migrated["instances"][0]["id"], "inst_1");
    }

    #[test]
    fn future_schema_is_rejected_not_truncated() {
        let err = migrate_instance(json!({ "schemaVersion": 3, "id": "inst_1" }))
            .expect_err("未来版本必须报错");
        assert_eq!(err, SchemaError::Unsupported(3));

        let err = migrate_registry(json!({ "schemaVersion": 3, "instances": [] }))
            .expect_err("未来版本必须报错");
        assert_eq!(err, SchemaError::Unsupported(3));
    }

    #[test]
    fn missing_version_is_rejected() {
        assert_eq!(
            migrate_instance(json!({ "id": "inst_1" })).expect_err("缺版本必须报错"),
            SchemaError::MissingVersion
        );
    }
}
