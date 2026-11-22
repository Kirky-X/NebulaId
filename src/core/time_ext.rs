// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

//! chrono → time 迁移兼容层。
//!
//! 提供 chrono 风格的方法名，使调用点无需逐处改写；输出格式严格钉回 chrono 行为：
//! - `to_rfc3339()`：chrono 的 `DateTime::to_rfc3339()` 对 UTC 输出 `+00:00`（而非
//!   time 内建 `Rfc3339` 的 `Z`），小数秒遵循 `SecondsFormat::AutoSi`。
//! - `naive_utc()` / `and_utc()`：OffsetDateTime 与 PrimitiveDateTime 互转。
//! - `timestamp()` / `timestamp_millis()`：Unix 秒 / 毫秒。

#[allow(unused_imports)]
use time::format_description::well_known::Rfc3339;
#[allow(unused_imports)]
use time::{Duration, OffsetDateTime, PrimitiveDateTime};

/// 对应 chrono 的 `DateTime<Tz>` / `PrimitiveDateTime` 常用方法。
#[allow(dead_code)]
pub trait TimeCompat {
    /// chrono `OffsetDateTime::naive_utc()` → 去掉时区得 PrimitiveDateTime。
    fn naive_utc(self) -> PrimitiveDateTime;
    /// chrono `PrimitiveDateTime::and_utc()` → 按 UTC 解释得到 OffsetDateTime。
    fn and_utc(self) -> OffsetDateTime;
    /// chrono `DateTime::to_rfc3339()`：UTC 输出 `+00:00`，AutoSi 小数秒。
    fn to_rfc3339(&self) -> String;
    /// chrono `DateTime::timestamp()`：Unix 秒。
    fn timestamp(&self) -> i64;
    /// chrono `DateTime::timestamp_millis()`：Unix 毫秒。
    fn timestamp_millis(&self) -> i64;
}

/// 将 time 的 `Rfc3339` 输出（UTC 为 `Z`）转成 chrono `to_rfc3339()` 的 `+00:00`。
fn chrono_rfc3339(dt: OffsetDateTime) -> String {
    let s = dt.format(&Rfc3339).unwrap_or_default();
    match s.strip_suffix('Z') {
        Some(base) => format!("{base}+00:00"),
        None => s,
    }
}

impl TimeCompat for OffsetDateTime {
    fn naive_utc(self) -> PrimitiveDateTime {
        PrimitiveDateTime::new(self.date(), self.time())
    }

    fn and_utc(self) -> OffsetDateTime {
        self
    }

    fn to_rfc3339(&self) -> String {
        chrono_rfc3339(*self)
    }

    fn timestamp(&self) -> i64 {
        self.unix_timestamp()
    }

    fn timestamp_millis(&self) -> i64 {
        (self.unix_timestamp_nanos() / 1_000_000) as i64
    }
}

impl TimeCompat for PrimitiveDateTime {
    fn naive_utc(self) -> PrimitiveDateTime {
        self
    }

    fn and_utc(self) -> OffsetDateTime {
        self.assume_utc()
    }

    fn to_rfc3339(&self) -> String {
        chrono_rfc3339(self.assume_utc())
    }

    fn timestamp(&self) -> i64 {
        self.assume_utc().unix_timestamp()
    }

    fn timestamp_millis(&self) -> i64 {
        (self.assume_utc().unix_timestamp_nanos() / 1_000_000) as i64
    }
}

/// 对应 chrono `Duration` 的 `num_seconds()` / `num_days()` 方法。
#[allow(dead_code)]
pub trait DurationCompat {
    fn num_seconds(&self) -> i64;
    fn num_days(&self) -> i64;
}

impl DurationCompat for Duration {
    fn num_seconds(&self) -> i64 {
        self.whole_seconds()
    }

    fn num_days(&self) -> i64 {
        self.whole_days()
    }
}

/// chrono `DateTime::parse_from_rfc3339` 的等价。
pub fn parse_from_rfc3339(input: &str) -> Result<OffsetDateTime, time::error::Parse> {
    OffsetDateTime::parse(input, &Rfc3339)
}
