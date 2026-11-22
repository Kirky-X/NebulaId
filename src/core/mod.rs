// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

//! Core module - 核心业务逻辑

// Public API modules (re-exported in lib.rs)
pub mod algorithm;
#[cfg(feature = "database")]
pub mod auth;
pub mod config;
#[cfg(feature = "database")]
pub mod database;
pub mod i18n;
pub mod monitoring;
pub(crate) mod time_ext;
pub mod types;

// Coordinator module (按 feature 条件编译)
pub mod coordinator;

#[cfg(test)]
mod tests;

// Public API re-exports
pub use types::*;

pub use algorithm::{
    AlgorithmBuilder, AlgorithmMetricsSnapshot, GenerateContext, HealthStatus, IdAlgorithm,
    IdGenerator,
};

pub use types::{Id, IdBatch};

pub use config::{Config, TlsConfig};

// Re-export oxcache types for convenience
#[cfg(feature = "server")]
pub use oxcache::Cache;

#[cfg(feature = "etcd")]
pub use coordinator::{
    DistributedLock, EtcdClusterHealthMonitor, EtcdDistributedLock, EtcdLockGuard, LockError,
    LockGuard,
};

#[cfg(not(feature = "etcd"))]
pub use coordinator::{
    DistributedLock, LocalDistributedLock, LocalLockGuard, LockError, LockGuard,
};
