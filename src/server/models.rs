// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

#[allow(unused_imports)]
use crate::core::time_ext::TimeCompat;
#[allow(unused_imports)]
use time::{OffsetDateTime, PrimitiveDateTime};

use sdforge::utoipa::ToSchema;
use sdforge::validator::Validate;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

/// Health status of the system
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub enum HealthStatus {
    /// System is operating normally
    Healthy,
    /// System is degraded but still operational
    Degraded,
    /// System is not operational
    Unhealthy,
}

impl std::fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HealthStatus::Healthy => write!(f, "healthy"),
            HealthStatus::Degraded => write!(f, "degraded"),
            HealthStatus::Unhealthy => write!(f, "unhealthy"),
        }
    }
}

impl From<&str> for HealthStatus {
    fn from(s: &str) -> Self {
        match s {
            "healthy" => HealthStatus::Healthy,
            "degraded" => HealthStatus::Degraded,
            "unhealthy" => HealthStatus::Unhealthy,
            _ => HealthStatus::Unhealthy,
        }
    }
}

impl From<String> for HealthStatus {
    fn from(s: String) -> Self {
        s.as_str().into()
    }
}

/// OpenAPI 示例值与 `docs/API_REFERENCE.md` 同口径（workspace `demo`、biz_tag `order`）。
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
#[schema(example = json!({
    "workspace": "demo",
    "group": "order",
    "biz_tag": "order",
    "algorithm": "segment"
}))]
pub struct GenerateRequest {
    #[validate(length(min = 1, max = 64))]
    #[schema(example = "demo")]
    pub workspace: String,

    #[validate(length(min = 1, max = 64))]
    #[schema(example = "order")]
    pub group: String,

    #[validate(length(min = 1, max = 64))]
    #[schema(example = "order")]
    pub biz_tag: String,

    #[validate(length(min = 1, max = 20))]
    #[schema(example = "segment")]
    pub algorithm: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "id": "123456789012345",
    "algorithm": "segment",
    "timestamp": "2026-09-17T08:00:00+00:00"
}))]
pub struct GenerateResponse {
    #[schema(example = "123456789012345")]
    pub id: String,
    #[schema(example = "segment")]
    pub algorithm: String,
    #[schema(example = "2026-09-17T08:00:00+00:00")]
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct BatchGenerateRequest {
    #[validate(length(min = 1, max = 64))]
    pub workspace: String,

    #[validate(length(min = 1, max = 64))]
    pub group: String,

    #[validate(length(min = 1, max = 64))]
    pub biz_tag: String,

    // 上限由 config.batch_generate.max_batch_size 运行时校验，静态 validator 仅保留下界。
    #[validate(range(min = 1))]
    pub size: Option<usize>,

    #[validate(length(min = 1, max = 20))]
    pub algorithm: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BatchGenerateResponse {
    pub ids: Vec<String>,
    pub size: usize,
    pub algorithm: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HealthResponse {
    pub status: HealthStatus,
    pub algorithm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReadyResponse {
    pub ready: bool,
    pub database: bool,
    pub cache: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiMetricsResponse {
    pub total_requests: u64,
    pub successful_generations: u64,
    pub failed_generations: u64,
    pub total_ids_generated: u64,
    pub avg_latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "code": 404,
    "business_code": "2001",
    "message": "Workspace not found",
    "details": null,
    "request_id": "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
    "timestamp": 1758096000000i64
}))]
pub struct ErrorResponse {
    pub code: i32,
    /// 结构化业务错误码（`ApiErrorCode` 的四位数字串，如 `"4001"`）。
    ///
    /// 与 HTTP 状态码 `code` 同源于 helpers 单张分类映射表（`CoreError` →
    /// 状态码 + 业务码一次判定）；客户端应以本字段做语义分支，不解析 `message`。
    pub business_code: String,
    pub message: String,
    pub details: Option<String>,
    /// 请求追踪 ID（响应装配处生成的 UUID v4；与审计日志关联）。
    pub request_id: String,
    /// 错误发生时间（毫秒级 Unix 时间戳，响应装配处生成）。
    pub timestamp: i64,
}

impl ErrorResponse {
    /// 构造统一错误信封。
    ///
    /// `business_code` 必须来自调用点的既定映射（`CoreError` 走
    /// `core_error_classification` 单表；handler 构造类错误用既定
    /// `ApiErrorCode`）；`request_id`/`timestamp` 装配处生成，保证可追踪。
    pub fn new(code: i32, business_code: ApiErrorCode, message: String) -> Self {
        Self {
            code,
            business_code: business_code.to_string(),
            message,
            details: None,
            request_id: uuid::Uuid::new_v4().to_string(),
            timestamp: OffsetDateTime::now_utc().timestamp_millis(),
        }
    }

    pub fn with_details(mut self, details: String) -> Self {
        self.details = Some(details);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ToSchema)]
/// 结构化 API 错误码（用于增强的错误处理）
pub enum ApiErrorCode {
    // 认证错误 (1xxx)
    Unauthorized = 1001,
    Forbidden = 1002,
    InvalidApiKey = 1003,
    ApiKeyExpired = 1004,
    ApiKeyDisabled = 1005,

    // 资源错误 (2xxx)
    WorkspaceNotFound = 2001,
    GroupNotFound = 2002,
    BizTagNotFound = 2003,
    ResourceAlreadyExists = 2004,

    // 验证错误 (3xxx)
    InvalidInput = 3001,
    ValidationError = 3002,
    MissingRequiredField = 3003,
    InvalidUuid = 3004,

    // 限流错误 (4xxx)
    RateLimitExceeded = 4001,

    // 服务器错误 (5xxx)
    InternalError = 5001,
    DatabaseError = 5002,
    CacheError = 5003,
    ServiceUnavailable = 5004,
}

impl std::fmt::Display for ApiErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}", *self as i32)
    }
}

/// Error message constants for consistent error responses
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorMessage {
    // Authentication errors
    InvalidApiKey,
    ApiKeyExpired,
    ApiKeyDisabled,

    // Resource errors
    WorkspaceNotFound,
    GroupNotFound,
    BizTagNotFound,

    // Validation errors
    InvalidInput,
    InvalidIdFormat,
    InvalidAlgorithmType,

    // Rate limiting
    RateLimitExceeded,

    // Server errors
    InternalError,
    DatabaseError,
    CacheError,
    ServiceUnavailable,
    AlgorithmError,
    ConfigurationError,
}

impl ErrorMessage {
    /// Get the user-friendly error message
    pub fn message(&self) -> &'static str {
        match self {
            // Authentication
            ErrorMessage::InvalidApiKey => "Invalid API key signature",
            ErrorMessage::ApiKeyExpired => "API key has expired",
            ErrorMessage::ApiKeyDisabled => "API key has been disabled",

            // Resources
            ErrorMessage::WorkspaceNotFound => "Workspace not found",
            ErrorMessage::GroupNotFound => "Group not found",
            ErrorMessage::BizTagNotFound => "Biz tag not found",

            // Validation
            ErrorMessage::InvalidInput => "Invalid input",
            ErrorMessage::InvalidIdFormat => "Invalid ID format",
            ErrorMessage::InvalidAlgorithmType => "Invalid algorithm type",

            // Rate limiting
            ErrorMessage::RateLimitExceeded => "Rate limit exceeded",

            // Server errors
            ErrorMessage::InternalError => "Internal server error",
            ErrorMessage::DatabaseError => "Database operation failed",
            ErrorMessage::CacheError => "Cache service unavailable",
            ErrorMessage::ServiceUnavailable => "Service unavailable",
            ErrorMessage::AlgorithmError => "ID generation algorithm error",
            ErrorMessage::ConfigurationError => "Configuration error",
        }
    }

    /// Get error message with context (for development/debugging)
    pub fn with_context(&self, context: &str) -> String {
        match self {
            ErrorMessage::InvalidInput
            | ErrorMessage::InvalidIdFormat
            | ErrorMessage::InvalidAlgorithmType
            | ErrorMessage::WorkspaceNotFound
            | ErrorMessage::GroupNotFound
            | ErrorMessage::BizTagNotFound
            | ErrorMessage::DatabaseError
            | ErrorMessage::CacheError
            | ErrorMessage::ConfigurationError
            | ErrorMessage::AlgorithmError => {
                format!("{}: {}", self.message(), context)
            }
            _ => self.message().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyInfo {
    pub key_id: String,
    pub workspace_id: String,
    pub created_at: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MetricsResponse {
    pub total_requests: u64,
    pub successful_generations: u64,
    pub failed_generations: u64,
    pub total_ids_generated: u64,
    pub avg_latency_ms: u64,
    pub uptime_seconds: u64,
    pub database: DatabaseMetrics,
    pub cache: CacheMetrics,
    pub algorithms: Vec<AlgorithmMetrics>,
    pub degradation_metrics: Vec<DegradationMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatabaseMetrics {
    pub status: HealthStatus,
    pub connection_pool: ConnectionPoolMetrics,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConnectionPoolMetrics {
    pub active_connections: u32,
    pub idle_connections: u32,
    pub max_connections: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CacheMetrics {
    pub status: HealthStatus,
    /// 缓存命中率。`has_cache = false` 时 `hit_rate = 0.0` 表示「无缓存
    /// 概念」，不是「命中率 0%」；客户端须先检查 `has_cache`。
    pub hit_rate: f64,
    /// 当前部署是否有缓存算法。`false` 时 `hit_rate` 无意义（恒 0.0），
    /// 客户端不应展示；`true` 时 `hit_rate` 为所有缓存算法的平均命中率。
    pub has_cache: bool,
    pub memory_usage_mb: Option<u64>,
    pub key_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AlgorithmMetrics {
    pub algorithm: String,
    pub status: HealthStatus,
    pub total_generated: u64,
    pub total_failed: u64,
    /// 最近请求延迟分位数（毫秒），由路由层观测的环形样本计算。
    /// `0.0` 表示该算法尚未经过路由层观测，不是"延迟为 0"。
    pub p50_latency_ms: f64,
    pub p99_latency_ms: f64,
    pub p999_latency_ms: f64,
    /// 累计观测到的时钟回拨次数（雪花算法时钟回拨告警的真实信号）。
    pub clock_backwards: u64,
    /// `None` 表示该算法无缓存概念，`Some(rate)` 表示真实命中率。
    pub cache_hit_rate: Option<f64>,
}

/// 降级管理器的逐算法健康/熔断指标，由 `DegradationManager::get_algorithm_metrics` 提供。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DegradationMetrics {
    pub algorithm: String,
    pub total_requests: u64,
    pub total_successes: u64,
    pub total_failures: u64,
    pub success_rate: f64,
    pub consecutive_failures: u8,
    pub consecutive_successes: u8,
    pub circuit_breaker_state: String,
    pub is_degraded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
#[schema(example = json!({
    "id": "123456789012345",
    "workspace": "demo",
    "group": "order",
    "biz_tag": "order",
    "algorithm": "segment"
}))]
pub struct ParseRequest {
    #[schema(example = "123456789012345")]
    pub id: String,

    #[validate(length(min = 1, max = 64))]
    #[schema(example = "demo")]
    pub workspace: String,

    #[validate(length(min = 1, max = 64))]
    #[schema(example = "order")]
    pub group: String,

    #[validate(length(min = 1, max = 64))]
    #[schema(example = "order")]
    pub biz_tag: String,

    #[validate(length(min = 0, max = 32))]
    #[serde(default)]
    #[schema(example = "segment")]
    pub algorithm: String,

    /// UUID v8 归属候选三元组（可验证 shard 是否匹配）。
    #[serde(default)]
    pub attribution: Option<AttributionCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AttributionCandidate {
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub biz_tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "original_id": "123456789012345",
    "numeric_value": "123456789012345",
    "algorithm": "segment",
    "metadata": {
        "timestamp": 1758096000000u64,
        "datacenter_id": 0,
        "worker_id": 0,
        "sequence": 1,
        "algorithm": "segment",
        "biz_tag": "order"
    },
    "timestamp": "2026-09-17T08:00:00+00:00"
}))]
pub struct ParseResponse {
    #[schema(example = "123456789012345")]
    pub original_id: String,
    #[schema(example = "123456789012345")]
    pub numeric_value: String,
    #[schema(example = "segment")]
    pub algorithm: String,
    pub metadata: IdMetadataResponse,
    #[schema(example = "2026-09-17T08:00:00+00:00")]
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IdMetadataResponse {
    pub timestamp: u64,
    pub datacenter_id: u8,
    pub worker_id: u16,
    pub sequence: u16,
    pub algorithm: String,
    pub biz_tag: String,
    /// UUID v8 全位段反解字段（缺省缺席，既有消费方零破坏）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dc_id: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id_v8: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shard: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counter: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rand: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution_verified: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ConfigResponse {
    pub app: NebulaIdConfigInfo,
    pub database: DatabaseConfigInfo,
    pub algorithm: AlgorithmConfigInfo,
    pub monitoring: MonitoringConfigInfo,
    pub logging: LoggingConfigInfo,
    pub rate_limit: RateLimitConfigInfo,
    pub tls: TlsConfigInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NebulaIdConfigInfo {
    pub name: String,
    pub host: String,
    pub http_port: u16,
    pub grpc_port: u16,
    pub dc_id: u8,
    pub worker_id: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatabaseConfigInfo {
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    pub max_connections: u32,
    pub min_connections: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SecureConfigResponse {
    pub app: NebulaIdConfigInfo,
    pub algorithm: AlgorithmConfigInfo,
    pub monitoring: MonitoringConfigInfo,
    pub logging: LoggingConfigInfo,
    pub rate_limit: RateLimitConfigInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AlgorithmConfigInfo {
    pub default: String,
    pub segment: SegmentConfigInfo,
    pub snowflake: SnowflakeConfigInfo,
    pub uuid_v8: UuidV8ConfigInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SegmentConfigInfo {
    pub base_step: u64,
    pub min_step: u64,
    pub max_step: u64,
    pub switch_threshold: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SnowflakeConfigInfo {
    pub datacenter_id_bits: u8,
    pub worker_id_bits: u8,
    pub sequence_bits: u8,
    pub clock_drift_threshold_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UuidV8ConfigInfo {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MonitoringConfigInfo {
    pub metrics_enabled: bool,
    pub metrics_path: String,
    pub tracing_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LoggingConfigInfo {
    pub level: String,
    pub format: String,
    pub include_location: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RateLimitConfigInfo {
    pub enabled: bool,
    pub default_rps: u32,
    pub burst_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TlsConfigInfo {
    pub enabled: bool,
    pub http_enabled: bool,
    pub grpc_enabled: bool,
    pub has_cert: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct UpdateRateLimitRequest {
    #[validate(range(min = 1, max = 1000000))]
    pub default_rps: Option<u32>,

    #[validate(range(min = 1, max = 1000))]
    pub burst_size: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct UpdateLoggingRequest {
    #[validate(length(min = 1, max = 20))]
    pub level: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct SetAlgorithmRequest {
    #[validate(length(min = 1, max = 64))]
    pub biz_tag: String,

    #[validate(length(min = 1, max = 20))]
    pub algorithm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetAlgorithmResponse {
    pub success: bool,
    pub biz_tag: String,
    pub algorithm: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UpdateConfigResponse {
    pub success: bool,
    pub message: String,
    pub config: Option<ConfigResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiInfoResponse {
    pub name: String,
    pub version: String,
    pub description: String,
    pub endpoints: Vec<String>,
}

// BizTag Models

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct CreateBizTagRequest {
    #[serde_as(as = "serde_with::DisplayFromStr")]
    pub workspace_id: uuid::Uuid,

    #[serde_as(as = "serde_with::DisplayFromStr")]
    pub group_id: uuid::Uuid,

    #[validate(length(min = 1, max = 64))]
    pub name: String,

    #[validate(length(max = 512))]
    pub description: Option<String>,

    #[validate(length(min = 1, max = 20))]
    pub algorithm: Option<String>,

    #[validate(length(min = 1, max = 20))]
    pub format: Option<String>,

    #[validate(length(max = 50))]
    pub prefix: Option<String>,

    #[validate(range(min = 1, max = 1000000))]
    pub base_step: Option<i32>,

    #[validate(range(min = 1, max = 10000000))]
    pub max_step: Option<i32>,

    pub datacenter_ids: Option<Vec<i32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct UpdateBizTagRequest {
    #[validate(length(min = 1, max = 64))]
    pub name: Option<String>,

    #[validate(length(max = 512))]
    pub description: Option<String>,

    #[validate(length(min = 1, max = 20))]
    pub algorithm: Option<String>,

    #[validate(length(min = 1, max = 20))]
    pub format: Option<String>,

    #[validate(length(max = 50))]
    pub prefix: Option<String>,

    #[validate(range(min = 1, max = 1000000))]
    pub base_step: Option<i32>,

    #[validate(range(min = 1, max = 10000000))]
    pub max_step: Option<i32>,

    pub datacenter_ids: Option<Vec<i32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BizTagResponse {
    pub id: String,
    pub workspace_id: String,
    pub group_id: String,
    pub name: String,
    pub description: Option<String>,
    pub algorithm: String,
    pub format: String,
    pub prefix: String,
    pub base_step: i32,
    pub max_step: i32,
    pub datacenter_ids: Vec<i32>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BizTagListResponse {
    pub biz_tags: Vec<BizTagResponse>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct PaginationParams {
    pub workspace_id: Option<String>, // Optional: filter by workspace
    #[serde(default = "default_page")]
    pub page: u64,

    #[serde(default = "default_page_size")]
    #[validate(range(min = 1, max = 100))]
    pub page_size: u64,
}

fn default_page() -> u64 {
    1
}

fn default_page_size() -> u64 {
    20
}

/// Query params for listing groups (requires workspace parameter)
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct GroupListParams {
    pub workspace: String,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_page_size")]
    #[validate(range(min = 1, max = 100))]
    pub page_size: u64,
}

/// Shared utility: Convert PrimitiveDateTime to RFC3339 formatted string
pub fn naive_to_rfc3339(dt: PrimitiveDateTime) -> String {
    dt.and_utc().to_rfc3339()
}

/// Shared utility: Convert `DateTime<FixedOffset>` to RFC3339 formatted string
pub fn datetime_to_rfc3339(dt: OffsetDateTime) -> String {
    dt.to_rfc3339()
}

// API Key Models

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct CreateApiKeyRequest {
    pub workspace_id: Option<String>, // Optional: None for admin keys, required for user keys
    #[validate(length(min = 1, max = 64))]
    pub name: String,

    pub description: Option<String>,

    #[validate(length(min = 1, max = 20))]
    pub role: Option<String>, // "admin" or "user"

    #[validate(range(min = 100, max = 1000000))]
    pub rate_limit: Option<i32>,

    pub expires_at: Option<String>, // RFC3339 format
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyResponse {
    pub id: String,
    pub key_id: String,
    pub key_prefix: String,
    pub name: String,
    pub description: Option<String>,
    pub role: String,
    pub rate_limit: i32,
    pub enabled: bool,
    pub expires_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyWithSecretResponse {
    pub key: ApiKeyResponse,
    pub key_secret: String, // Only returned on creation
    /// 轮换后的宽限期截止时刻（RFC3339）；`null` = 未开启宽限期，上一代凭证即刻失效。
    pub grace_expires_at: Option<String>,
}

/// 内部模型 → HTTP wire 的单一映射：`Anonymous` 角色不落库（与
/// `workspace_handlers.rs::regenerate_user_key` 同名防御一致），数据库
/// 出现该行说明被外部直接写入，显性报错而非渲染成 "anonymous" 下发。
impl TryFrom<crate::core::database::ApiKeyResponse> for ApiKeyResponse {
    type Error = crate::core::types::CoreError;

    fn try_from(
        key: crate::core::database::ApiKeyResponse,
    ) -> std::result::Result<Self, Self::Error> {
        Ok(ApiKeyResponse {
            id: key.id.to_string(),
            key_id: key.key_id,
            key_prefix: key.key_prefix,
            name: key.name,
            description: key.description,
            role: match key.role {
                crate::core::database::ApiKeyRole::Admin => "admin".to_string(),
                crate::core::database::ApiKeyRole::User => "user".to_string(),
                crate::core::database::ApiKeyRole::Anonymous => {
                    return Err(crate::core::types::CoreError::InternalError(
                        "Anonymous role should not be persisted in database".to_string(),
                    ))
                }
            },
            rate_limit: key.rate_limit,
            enabled: key.enabled,
            expires_at: key.expires_at.map(naive_to_rfc3339),
            created_at: naive_to_rfc3339(key.created_at),
        })
    }
}

/// 列表元素为 `ApiKey`：先由核心层收敛成 `ApiKeyResponse`，再复用上面唯一的 wire 映射。
impl TryFrom<crate::core::database::ApiKey> for ApiKeyResponse {
    type Error = crate::core::types::CoreError;

    fn try_from(key: crate::core::database::ApiKey) -> std::result::Result<Self, Self::Error> {
        Self::try_from(crate::core::database::ApiKeyResponse::from(key))
    }
}

/// 同 [`ApiKeyResponse`]：创建/轮换响应只有一个映射来源。
impl TryFrom<crate::core::database::ApiKeyWithSecret> for ApiKeyWithSecretResponse {
    type Error = crate::core::types::CoreError;

    fn try_from(
        value: crate::core::database::ApiKeyWithSecret,
    ) -> std::result::Result<Self, Self::Error> {
        Ok(ApiKeyWithSecretResponse {
            key: ApiKeyResponse::try_from(value.key)?,
            key_secret: value.key_secret,
            grace_expires_at: value.grace_expires_at.map(naive_to_rfc3339),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyListResponse {
    pub api_keys: Vec<ApiKeyResponse>,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RevokeApiKeyResponse {
    pub success: bool,
    pub message: String,
}

// Workspace Models

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct CreateWorkspaceRequest {
    #[validate(length(min = 1, max = 64))]
    pub name: String,

    pub description: Option<String>,

    #[validate(range(min = 1, max = 1000))]
    pub max_groups: Option<i32>,

    #[validate(range(min = 1, max = 10000))]
    pub max_biz_tags: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UserApiKeyInfo {
    pub key_id: String,
    pub key_secret: String,
    pub key_prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceResponse {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
    pub max_groups: i32,
    pub max_biz_tags: i32,
    pub created_at: String,
    pub updated_at: String,
    pub user_api_key: Option<UserApiKeyInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceListResponse {
    pub workspaces: Vec<WorkspaceResponse>,
    pub total: u64,
}

// Group Models

#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
#[validate(crate = "::sdforge::validator")]
pub struct CreateGroupRequest {
    #[validate(length(min = 1, max = 64))]
    pub workspace: String, // workspace name

    #[validate(length(min = 1, max = 64))]
    pub name: String,

    pub description: Option<String>,

    #[validate(range(min = 1, max = 1000))]
    pub max_biz_tags: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GroupResponse {
    pub id: String,
    pub workspace_id: String,
    pub workspace_name: String,
    pub name: String,
    pub description: Option<String>,
    pub max_biz_tags: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GroupListResponse {
    pub groups: Vec<GroupResponse>,
    pub total: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::database::{ApiKeyResponse as CoreApiKeyResponse, ApiKeyRole as CoreRole};

    fn core_api_key_response(role: CoreRole) -> CoreApiKeyResponse {
        let now = OffsetDateTime::now_utc().naive_utc();
        CoreApiKeyResponse {
            id: uuid::Uuid::new_v4(),
            key_id: "k".to_string(),
            key_prefix: "nino_".to_string(),
            name: "test".to_string(),
            description: None,
            role,
            rate_limit: 100,
            enabled: true,
            expires_at: None,
            created_at: now,
        }
    }

    #[test]
    fn test_api_key_response_try_from_admin_and_user() {
        let admin = ApiKeyResponse::try_from(core_api_key_response(CoreRole::Admin)).unwrap();
        assert_eq!(admin.role, "admin");
        let user = ApiKeyResponse::try_from(core_api_key_response(CoreRole::User)).unwrap();
        assert_eq!(user.role, "user");
    }

    #[test]
    fn test_api_key_response_try_from_anonymous_is_rejected() {
        let err = ApiKeyResponse::try_from(core_api_key_response(CoreRole::Anonymous)).unwrap_err();
        assert!(err.to_string().contains("Anonymous"));
    }

    // HealthStatus::Display

    #[test]
    fn test_health_status_display_healthy() {
        assert_eq!(HealthStatus::Healthy.to_string(), "healthy");
    }

    #[test]
    fn test_health_status_display_degraded() {
        assert_eq!(HealthStatus::Degraded.to_string(), "degraded");
    }

    #[test]
    fn test_health_status_display_unhealthy() {
        assert_eq!(HealthStatus::Unhealthy.to_string(), "unhealthy");
    }

    // HealthStatus::From<&str>

    #[test]
    fn test_health_status_from_str_known_values() {
        assert_eq!(HealthStatus::from("healthy"), HealthStatus::Healthy);
        assert_eq!(HealthStatus::from("degraded"), HealthStatus::Degraded);
        assert_eq!(HealthStatus::from("unhealthy"), HealthStatus::Unhealthy);
    }

    #[test]
    fn test_health_status_from_str_unknown_defaults_to_unhealthy() {
        // Unknown strings must fall back to Unhealthy (fail-closed).
        assert_eq!(HealthStatus::from("unknown"), HealthStatus::Unhealthy);
        assert_eq!(HealthStatus::from(""), HealthStatus::Unhealthy);
        // Case-sensitive: "HEALTHY" is not "healthy".
        assert_eq!(HealthStatus::from("HEALTHY"), HealthStatus::Unhealthy);
    }

    // HealthStatus::From<String>

    #[test]
    fn test_health_status_from_string_delegates_to_str() {
        assert_eq!(
            HealthStatus::from("healthy".to_string()),
            HealthStatus::Healthy
        );
        assert_eq!(
            HealthStatus::from("degraded".to_string()),
            HealthStatus::Degraded
        );
        assert_eq!(
            HealthStatus::from("unhealthy".to_string()),
            HealthStatus::Unhealthy
        );
        assert_eq!(
            HealthStatus::from("bogus".to_string()),
            HealthStatus::Unhealthy
        );
    }

    // HealthStatus serde round-trip

    #[test]
    fn test_health_status_serde_roundtrip_preserves_variants() {
        for status in [
            HealthStatus::Healthy,
            HealthStatus::Degraded,
            HealthStatus::Unhealthy,
        ] {
            let json = serde_json::to_string(&status).unwrap();
            let back: HealthStatus = serde_json::from_str(&json).unwrap();
            assert_eq!(back, status);
        }
    }

    // ErrorResponse（统一错误信封）

    #[test]
    fn test_error_response_new_omits_details() {
        let resp = ErrorResponse::new(
            404,
            ApiErrorCode::WorkspaceNotFound,
            "Not Found".to_string(),
        );
        assert_eq!(resp.code, 404);
        assert_eq!(resp.business_code, "2001");
        assert_eq!(resp.message, "Not Found");
        assert_eq!(resp.details, None);
        assert!(!resp.request_id.is_empty());
        assert!(resp.timestamp > 0);
    }

    #[test]
    fn test_error_response_with_details_attaches_details() {
        let resp = ErrorResponse::new(500, ApiErrorCode::InternalError, "Internal".to_string())
            .with_details("db down".to_string());
        assert_eq!(resp.code, 500);
        assert_eq!(resp.business_code, "5001");
        assert_eq!(resp.message, "Internal");
        assert_eq!(resp.details, Some("db down".to_string()));
    }

    #[test]
    fn test_error_response_serde_roundtrip_with_details() {
        let resp = ErrorResponse::new(400, ApiErrorCode::ValidationError, "Bad".to_string())
            .with_details("missing field".to_string());
        let json = serde_json::to_string(&resp).unwrap();
        let back: ErrorResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.code, 400);
        assert_eq!(back.business_code, "3002");
        assert_eq!(back.message, "Bad");
        assert_eq!(back.details, Some("missing field".to_string()));
        assert_eq!(back.request_id, resp.request_id);
        assert_eq!(back.timestamp, resp.timestamp);
    }

    #[test]
    fn test_error_response_serde_roundtrip_without_details() {
        let resp = ErrorResponse::new(
            404,
            ApiErrorCode::WorkspaceNotFound,
            "Not Found".to_string(),
        );
        let json = serde_json::to_string(&resp).unwrap();
        let back: ErrorResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.code, 404);
        assert_eq!(back.business_code, "2001");
        assert_eq!(back.message, "Not Found");
        assert_eq!(back.details, None);
    }

    #[test]
    fn test_error_response_request_id_is_uuid_v4() {
        let resp = ErrorResponse::new(
            429,
            ApiErrorCode::RateLimitExceeded,
            "slow down".to_string(),
        );
        let parsed =
            uuid::Uuid::parse_str(&resp.request_id).expect("request_id must be a valid UUID");
        assert_eq!(parsed.get_version_num(), 4, "request_id must be a UUID v4");
    }

    // ApiErrorCode::Display

    #[test]
    fn test_api_error_code_display_all_variants() {
        assert_eq!(ApiErrorCode::Unauthorized.to_string(), "1001");
        assert_eq!(ApiErrorCode::Forbidden.to_string(), "1002");
        assert_eq!(ApiErrorCode::InvalidApiKey.to_string(), "1003");
        assert_eq!(ApiErrorCode::ApiKeyExpired.to_string(), "1004");
        assert_eq!(ApiErrorCode::ApiKeyDisabled.to_string(), "1005");
        assert_eq!(ApiErrorCode::WorkspaceNotFound.to_string(), "2001");
        assert_eq!(ApiErrorCode::GroupNotFound.to_string(), "2002");
        assert_eq!(ApiErrorCode::BizTagNotFound.to_string(), "2003");
        assert_eq!(ApiErrorCode::ResourceAlreadyExists.to_string(), "2004");
        assert_eq!(ApiErrorCode::InvalidInput.to_string(), "3001");
        assert_eq!(ApiErrorCode::ValidationError.to_string(), "3002");
        assert_eq!(ApiErrorCode::MissingRequiredField.to_string(), "3003");
        assert_eq!(ApiErrorCode::InvalidUuid.to_string(), "3004");
        assert_eq!(ApiErrorCode::RateLimitExceeded.to_string(), "4001");
        assert_eq!(ApiErrorCode::InternalError.to_string(), "5001");
        assert_eq!(ApiErrorCode::DatabaseError.to_string(), "5002");
        assert_eq!(ApiErrorCode::CacheError.to_string(), "5003");
        assert_eq!(ApiErrorCode::ServiceUnavailable.to_string(), "5004");
    }

    // —— ApiErrorResponse 双格式已移除
    // 业务码映射的钉桩改由 helpers 的 `core_error_classification` 单表测试承接。

    // ErrorMessage::message

    #[test]
    fn test_error_message_returns_user_friendly_strings() {
        assert_eq!(
            ErrorMessage::InvalidApiKey.message(),
            "Invalid API key signature"
        );
        assert_eq!(ErrorMessage::ApiKeyExpired.message(), "API key has expired");
        assert_eq!(
            ErrorMessage::ApiKeyDisabled.message(),
            "API key has been disabled"
        );
        assert_eq!(
            ErrorMessage::WorkspaceNotFound.message(),
            "Workspace not found"
        );
        assert_eq!(ErrorMessage::GroupNotFound.message(), "Group not found");
        assert_eq!(ErrorMessage::BizTagNotFound.message(), "Biz tag not found");
        assert_eq!(ErrorMessage::InvalidInput.message(), "Invalid input");
        assert_eq!(ErrorMessage::InvalidIdFormat.message(), "Invalid ID format");
        assert_eq!(
            ErrorMessage::InvalidAlgorithmType.message(),
            "Invalid algorithm type"
        );
        assert_eq!(
            ErrorMessage::RateLimitExceeded.message(),
            "Rate limit exceeded"
        );
        assert_eq!(
            ErrorMessage::InternalError.message(),
            "Internal server error"
        );
        assert_eq!(
            ErrorMessage::DatabaseError.message(),
            "Database operation failed"
        );
        assert_eq!(
            ErrorMessage::CacheError.message(),
            "Cache service unavailable"
        );
        assert_eq!(
            ErrorMessage::ServiceUnavailable.message(),
            "Service unavailable"
        );
        assert_eq!(
            ErrorMessage::AlgorithmError.message(),
            "ID generation algorithm error"
        );
        assert_eq!(
            ErrorMessage::ConfigurationError.message(),
            "Configuration error"
        );
    }

    // ErrorMessage::with_context (context-appending branch)

    #[test]
    fn test_error_message_with_context_invalid_input_appends_context() {
        assert_eq!(
            ErrorMessage::InvalidInput.with_context("missing field"),
            "Invalid input: missing field"
        );
    }

    #[test]
    fn test_error_message_with_context_invalid_id_format_appends_context() {
        assert_eq!(
            ErrorMessage::InvalidIdFormat.with_context("bad uuid"),
            "Invalid ID format: bad uuid"
        );
    }

    #[test]
    fn test_error_message_with_context_invalid_algorithm_type_appends_context() {
        assert_eq!(
            ErrorMessage::InvalidAlgorithmType.with_context("foo"),
            "Invalid algorithm type: foo"
        );
    }

    #[test]
    fn test_error_message_with_context_resource_errors_append_context() {
        assert_eq!(
            ErrorMessage::WorkspaceNotFound.with_context("ws-1"),
            "Workspace not found: ws-1"
        );
        assert_eq!(
            ErrorMessage::GroupNotFound.with_context("g-1"),
            "Group not found: g-1"
        );
        assert_eq!(
            ErrorMessage::BizTagNotFound.with_context("tag-1"),
            "Biz tag not found: tag-1"
        );
    }

    #[test]
    fn test_error_message_with_context_server_errors_append_context() {
        assert_eq!(
            ErrorMessage::DatabaseError.with_context("conn refused"),
            "Database operation failed: conn refused"
        );
        assert_eq!(
            ErrorMessage::CacheError.with_context("redis down"),
            "Cache service unavailable: redis down"
        );
        assert_eq!(
            ErrorMessage::ConfigurationError.with_context("invalid toml"),
            "Configuration error: invalid toml"
        );
        assert_eq!(
            ErrorMessage::AlgorithmError.with_context("snowflake"),
            "ID generation algorithm error: snowflake"
        );
    }

    #[test]
    fn test_error_message_with_context_passthrough_variants_ignore_context() {
        // These variants fall into the `_ =>` arm and must NOT append context.
        assert_eq!(
            ErrorMessage::InvalidApiKey.with_context("ctx"),
            "Invalid API key signature"
        );
        assert_eq!(
            ErrorMessage::ApiKeyExpired.with_context("ctx"),
            "API key has expired"
        );
        assert_eq!(
            ErrorMessage::ApiKeyDisabled.with_context("ctx"),
            "API key has been disabled"
        );
        assert_eq!(
            ErrorMessage::RateLimitExceeded.with_context("ctx"),
            "Rate limit exceeded"
        );
        assert_eq!(
            ErrorMessage::InternalError.with_context("ctx"),
            "Internal server error"
        );
        assert_eq!(
            ErrorMessage::ServiceUnavailable.with_context("ctx"),
            "Service unavailable"
        );
    }

    // PaginationParams / GroupListParams serde defaults

    #[test]
    fn test_pagination_params_uses_defaults_when_empty() {
        let params: PaginationParams = serde_json::from_str("{}").unwrap();
        assert_eq!(params.page, 1);
        assert_eq!(params.page_size, 20);
        assert_eq!(params.workspace_id, None);
    }

    #[test]
    fn test_pagination_params_with_explicit_values() {
        let json = r#"{"page":3,"page_size":50,"workspace_id":"ws-1"}"#;
        let params: PaginationParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.page, 3);
        assert_eq!(params.page_size, 50);
        assert_eq!(params.workspace_id, Some("ws-1".to_string()));
    }

    #[test]
    fn test_group_list_params_uses_defaults() {
        let json = r#"{"workspace":"test"}"#;
        let params: GroupListParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.workspace, "test");
        assert_eq!(params.page, 1);
        assert_eq!(params.page_size, 20);
    }

    // datetime_to_rfc3339

    #[test]
    fn test_datetime_to_rfc3339_preserves_offset() {
        let dt = crate::core::time_ext::parse_from_rfc3339("2026-07-20T12:30:45+08:00").unwrap();
        let rfc = datetime_to_rfc3339(dt);
        assert_eq!(rfc, "2026-07-20T12:30:45+08:00");
    }

    #[test]
    fn test_datetime_to_rfc3339_utc() {
        let dt = crate::core::time_ext::parse_from_rfc3339("2026-01-15T08:00:00+00:00").unwrap();
        let rfc = datetime_to_rfc3339(dt);
        assert_eq!(rfc, "2026-01-15T08:00:00+00:00");
    }

    // naive_to_rfc3339 (additional robustness)

    #[test]
    fn test_naive_to_rfc3339_returns_valid_rfc3339_with_utc_offset() {
        let dt = PrimitiveDateTime::new(
            time::Date::from_calendar_date(2026, time::Month::July, 20).unwrap(),
            time::Time::from_hms(12, 30, 45).unwrap(),
        );
        let rfc = naive_to_rfc3339(dt);
        let parsed = crate::core::time_ext::parse_from_rfc3339(&rfc).unwrap();
        assert_eq!(parsed.timestamp(), dt.and_utc().timestamp());
        // PrimitiveDateTime is interpreted as UTC, so offset must be +00:00.
        // `local_minus_utc` is an inherent method on `FixedOffset`;
        // the redundant `.fix` call was removed (chrono 0.4.45 dropped
        // the `Offset::fix` method that required the `Offset` trait import).
        assert!(parsed.offset().is_utc());
    }

    // Request struct validation (Validate derive)

    #[test]
    fn test_generate_request_validation_accepts_valid_input() {
        let req = GenerateRequest {
            workspace: "ws".to_string(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            algorithm: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_generate_request_validation_rejects_empty_fields() {
        let req = GenerateRequest {
            workspace: String::new(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            algorithm: None,
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_batch_generate_request_validation_rejects_out_of_range_size() {
        let req = BatchGenerateRequest {
            workspace: "ws".to_string(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            size: Some(0),
            algorithm: None,
        };
        assert!(req.validate().is_err());

        // 静态 validator 仅保留 min=1 下界；上限改由
        // config.batch_generate.max_batch_size 在 handler 层动态校验
        let req2 = BatchGenerateRequest {
            workspace: "ws".to_string(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            size: Some(101),
            algorithm: None,
        };
        assert!(
            req2.validate().is_ok(),
            "size=101 不再受静态 max=100 限制，上限由配置决定"
        );
    }

    #[test]
    fn test_batch_generate_request_validation_accepts_valid_size() {
        let req = BatchGenerateRequest {
            workspace: "ws".to_string(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            size: Some(50),
            algorithm: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_parse_request_validation_accepts_empty_algorithm() {
        // algorithm field has #[serde(default)] and #[validate(length(min = 0, max = 32))]
        let req = ParseRequest {
            id: "123".to_string(),
            workspace: "ws".to_string(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            algorithm: String::new(),
            attribution: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_parse_request_validation_rejects_empty_workspace() {
        let req = ParseRequest {
            id: "123".to_string(),
            workspace: String::new(),
            group: "g".to_string(),
            biz_tag: "tag".to_string(),
            algorithm: String::new(),
            attribution: None,
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_update_rate_limit_request_validation_rejects_out_of_range() {
        let req = UpdateRateLimitRequest {
            default_rps: Some(0),
            burst_size: None,
        };
        assert!(req.validate().is_err());

        let req2 = UpdateRateLimitRequest {
            default_rps: None,
            burst_size: Some(0),
        };
        assert!(req2.validate().is_err());
    }

    #[test]
    fn test_update_rate_limit_request_validation_accepts_in_range() {
        let req = UpdateRateLimitRequest {
            default_rps: Some(100),
            burst_size: Some(50),
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_update_logging_request_validation_rejects_empty_level() {
        let req = UpdateLoggingRequest {
            level: Some(String::new()),
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_update_logging_request_validation_accepts_valid_level() {
        let req = UpdateLoggingRequest {
            level: Some("info".to_string()),
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_set_algorithm_request_validation_rejects_empty_biz_tag() {
        let req = SetAlgorithmRequest {
            biz_tag: String::new(),
            algorithm: "segment".to_string(),
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_set_algorithm_request_validation_accepts_valid_input() {
        let req = SetAlgorithmRequest {
            biz_tag: "tag".to_string(),
            algorithm: "segment".to_string(),
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_create_workspace_request_validation_rejects_invalid_max_groups() {
        let req = CreateWorkspaceRequest {
            name: "ws".to_string(),
            description: None,
            max_groups: Some(0),
            max_biz_tags: None,
        };
        assert!(req.validate().is_err());

        let req2 = CreateWorkspaceRequest {
            name: "ws".to_string(),
            description: None,
            max_groups: None,
            max_biz_tags: Some(10001),
        };
        assert!(req2.validate().is_err());
    }

    #[test]
    fn test_create_group_request_validation_rejects_empty_workspace() {
        let req = CreateGroupRequest {
            workspace: String::new(),
            name: "g".to_string(),
            description: None,
            max_biz_tags: None,
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_create_api_key_request_validation_accepts_admin_without_workspace() {
        let req = CreateApiKeyRequest {
            workspace_id: None,
            name: "admin-key".to_string(),
            description: None,
            role: Some("admin".to_string()),
            rate_limit: Some(1000),
            expires_at: None,
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_create_api_key_request_validation_rejects_out_of_range_rate_limit() {
        let req = CreateApiKeyRequest {
            workspace_id: None,
            name: "k".to_string(),
            description: None,
            role: Some("user".to_string()),
            rate_limit: Some(50), // below min=100
            expires_at: None,
        };
        assert!(req.validate().is_err());
    }
}

/// 容量预演请求（Snowflake 假设位布局与流量参数）。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DryRunRequest {
    pub datacenter_id_bits: u8,
    pub worker_id_bits: u8,
    pub sequence_bits: u8,
    #[serde(default)]
    pub worker_count: u32,
    pub rps: f64,
    pub duration_secs: u64,
    #[serde(default)]
    pub random_start: bool,
}

/// 容量预演报告响应（字段与 core DryRunReport 一一对应）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct DryRunReportResponse {
    pub model: String,
    pub capacity_per_ms: u64,
    pub capacity_per_window: u64,
    pub demand_estimate: u64,
    pub projected_exhaustions: u64,
    pub exhaustion_probability: f64,
    pub recommended_layout: Option<String>,
    pub note: Option<String>,
}

/// 容量视图响应（只读运维视图，挂认证路由不公开）。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapacityResponse {
    pub algorithms: Vec<AlgorithmCapacity>,
    pub degradation: DegradationView,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AlgorithmCapacity {
    pub algorithm: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence_remaining_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_drift_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_backwards_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p99_latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DegradationView {
    pub primary_algorithm: String,
    pub fallback_chain: Vec<String>,
    pub current_state: String,
}
