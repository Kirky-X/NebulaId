// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};
#[allow(unused_imports)]
use time::OffsetDateTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentInfo {
    pub id: i64,
    pub workspace_id: String,
    pub biz_tag: String,
    pub current_id: i64,
    pub max_id: i64,
    pub step: u32,
    pub delta: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    // 固定时刻：迁移到 time 后只改本 helper，下方断言一字不改。
    fn pinned_timestamp() -> OffsetDateTime {
        time::PrimitiveDateTime::new(
            time::Date::from_calendar_date(2026, time::Month::November, 18).unwrap(),
            time::Time::MIDNIGHT,
        )
        .assume_utc()
    }

    /// 钉格式：chrono OffsetDateTime serde 输出须为 Z 后缀、零小数位省略的 RFC3339。
    /// 迁移到 time 后本断言不改且仍全绿；旧格式字符串须能被 time 侧反序列化。
    #[test]
    fn segment_info_timestamp_serde_format_is_pinned() {
        let info = SegmentInfo {
            id: 1,
            workspace_id: "ws".to_string(),
            biz_tag: "tag".to_string(),
            current_id: 1,
            max_id: 100,
            step: 10,
            delta: 1,
            created_at: pinned_timestamp(),
            updated_at: pinned_timestamp(),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(
            json,
            r#"{"id":1,"workspace_id":"ws","biz_tag":"tag","current_id":1,"max_id":100,"step":10,"delta":1,"created_at":"2026-11-18T00:00:00Z","updated_at":"2026-11-18T00:00:00Z"}"#
        );
        let back: SegmentInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.created_at, pinned_timestamp());
        assert_eq!(back.updated_at, pinned_timestamp());
    }
}
