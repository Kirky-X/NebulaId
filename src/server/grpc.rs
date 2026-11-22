// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

#[allow(unused_imports)]
use time::Duration;

#[allow(unused_imports)]
use crate::core::time_ext::TimeCompat;
#[allow(unused_imports)]
use time::{OffsetDateTime, PrimitiveDateTime};

use crate::core::types::CoreError;
use crate::server::handlers::helpers::{authorize_workspace_access, core_error_to_grpc_status};
use crate::server::handlers::ApiHandlers;
use crate::server::middleware::api_key_auth::{parse_authorization_header, ApiKeyAuth, ApiKeyRole};
use crate::server::models::{BatchGenerateRequest, GenerateRequest, ParseRequest};
use async_trait::async_trait;
use sdforge::tonic::{Request, Response, Status};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

// Use pre-generated proto modules
use crate::server::proto::nebula::id::v1;

use v1::nebula_id_service_server::NebulaIdService;
use v1::{
    BatchGenerateRequest as GrpcBatchGenerateRequest,
    BatchGenerateResponse as GrpcBatchGenerateResponse, BatchGenerateStreamRequest,
    BatchGenerateStreamResponse, GenerateRequest as GrpcGenerateRequest,
    GenerateResponse as GrpcGenerateResponse, HealthCheckRequest, HealthCheckResponse,
    ParseRequest as GrpcParseRequest, ParseResponse as GrpcParseResponse,
};

pub struct GrpcServer {
    handlers: Arc<ApiHandlers>,
    /// 认证器。None = 不启用（既有测试/内网部署语义）。
    auth: Option<Arc<ApiKeyAuth>>,
}

/// HTTP 响应时间戳（RFC3339 文本）→ gRPC `int64` 时间戳（Unix 毫秒）。
///
/// proto 的 `timestamp` 是 `int64`，handlers 装配的是 RFC3339 文本；直接
/// 按 `i64` 解析恒失败并静默回退 0，使响应字段恒为 0（调用方拿到假时间）。
fn rfc3339_to_unix_millis(timestamp: &str) -> i64 {
    crate::core::time_ext::parse_from_rfc3339(timestamp)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

impl GrpcServer {
    pub fn new(handlers: Arc<ApiHandlers>) -> Self {
        Self {
            handlers,
            auth: None,
        }
    }

    /// 启用 API key 认证：启用后每个 RPC 入口先经 [`Self::authenticate`] 校验 metadata。
    pub fn with_auth(handlers: Arc<ApiHandlers>, auth: Arc<ApiKeyAuth>) -> Self {
        Self {
            handlers,
            auth: Some(auth),
        }
    }

    /// 单点认证：校验 `authorization` metadata（Basic/ApiKey 双格式），成功时
    /// 将 workspace_id 与角色注入 request extensions，覆盖全部 RPC（含双向流，
    /// request-init 先于流消费被校验）。失败映射：
    /// - 缺失/格式无效/凭证无效 → `unauthenticated`；key 被禁用或已过期 →
    ///   `permission_denied`；同 peer 5 分钟 10 次失败 → `resource_exhausted`
    ///   （与 HTTP 中间件共享同一失败桶）。
    /// - `auth.enabled=false` → 放行并记 `auth_disabled_request` 审计日志
    ///   （对齐 HTTP Anonymous 语义）。
    ///
    /// 对端 IP 取自 tonic 传输注入的 `TcpConnectInfo`（TLS 下为
    /// `TlsConnectInfo<TcpConnectInfo>`，[`Request::remote_addr`] 已封装两种
    /// 情况）；限流桶与审计日志均按直连 IP 归因，不可被头部伪造。
    ///
    /// 注：不走 `with_interceptor` 因其要求同步签名，而校验必须异步查库
    /// （Argon2id + DB），故改为各 RPC 入口一行调用本助手。
    pub(crate) async fn authenticate<T>(&self, request: Request<T>) -> Result<Request<T>, Status> {
        let Some(auth) = self.auth.as_ref() else {
            return Ok(request);
        };
        // 对端 IP 提前解析：禁用放行的审计行与失败拒绝行共用同一取值，避免重复读扩展。
        let client_ip = peer_ip(&request);

        if !auth.is_enabled() {
            // 放行不是「无事件」：HTTP 侧同语义会留 warn，gRPC 静默放行会让降级
            // 流量在审计里隐身；沿用 HTTP 侧 locale 键便于跨传输按同一 event 检索。
            tracing::warn!(
                event = "auth_disabled_request",
                client_ip = %client_ip,
                "{}",
                t!("log.server.middleware.api_key_auth.auth_disabled_request")
            );
            return Ok(request);
        }

        // 与 HTTP 中间件同源：先查失败桶，超限直接拒收，不再消耗解析/校验
        // 成本；桶体（阈值、窗口、容量阀）全部在 `ApiKeyAuth` 内共享同一计数器。
        if !auth.check_auth_failure_rate(&client_ip).await {
            return Err(Status::resource_exhausted(
                "Too many authentication attempts. Please try again later.",
            ));
        }

        let Some(value) = request
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
        else {
            return Err(reject(
                auth,
                &client_ip,
                "",
                "missing_authorization",
                &t!("log.server.middleware.api_key_auth.missing_auth_header"),
                Status::unauthenticated("missing authorization metadata"),
            )
            .await);
        };
        let Some((key_id, key_secret)) = parse_authorization_header(value) else {
            return Err(reject(
                auth,
                &client_ip,
                "",
                "unsupported_auth_format",
                &t!("log.server.middleware.api_key_auth.unsupported_auth_format"),
                Status::unauthenticated("invalid authorization format"),
            )
            .await);
        };

        match auth.validate_key(&key_id, &key_secret).await {
            Some(auth) => {
                let mut request = request;
                request.extensions_mut().insert(auth.workspace_id);
                request.extensions_mut().insert(auth.role);
                Ok(request)
            }
            // 校验 miss：回查 key 行区分「凭证无效」与「key 被禁用/已过期」
            None => Err(classify_miss(auth, &key_id, &client_ip).await),
        }
    }
}

/// 取 gRPC 对端 IP（直连地址，不可被头部伪造）；非 TCP 传输兜底 `"unknown"`，
/// 与 HTTP 侧 `api_key_auth.rs::get_client_ip` 的兜底语义一致。
fn peer_ip<T>(request: &Request<T>) -> String {
    request
        .remote_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// 从请求扩展中提取资源级授权所需的身份。
///
/// 认证启用且校验成功时，[`GrpcServer::authenticate`] 必然注入
/// `Option<uuid::Uuid>`（workspace_id）与 `ApiKeyRole` 两个扩展。二者缺失
/// 意味着认证未装配（`GrpcServer::new`，内网部署）或 `auth.enabled=false`
/// （降级放行）——两条路径都返回 `None`，由 [`authorize_namespace`] 跳过
/// 资源级判定，维持既有 e2e 钉住的降级语义。
fn auth_identity<T>(request: &Request<T>) -> Option<(ApiKeyRole, Option<uuid::Uuid>)> {
    let role = request.extensions().get::<ApiKeyRole>().cloned()?;
    let workspace_id = request.extensions().get::<Option<uuid::Uuid>>().copied()?;
    Some((role, workspace_id))
}

/// generate 系接口的资源级授权判定（与 HTTP 侧 `verify_user_role` +
/// `verify_user_workspace` 同源）：Admin key → `permission_denied`（generate
/// 类仅面向 User）；User key 的 namespace 经 config_service 反查 UUID，
/// 反查不到 → `not_found`，反查基础设施失败 → `internal`（固定文案，不透出
/// 内部错误）；成功后交 [`authorize_workspace_access`] 做角色租户判定，
/// 跨租户 → `permission_denied`。
///
/// 认证未装配 / 禁用（`identity = None`）时跳过判定放行：与既有
/// `bypasses_when_auth_disabled` 等 e2e 钉住的降级语义一致。
async fn authorize_namespace(
    handlers: &ApiHandlers,
    identity: Option<(ApiKeyRole, Option<uuid::Uuid>)>,
    namespace: &str,
) -> Result<(), Status> {
    let Some((role, key_workspace_id)) = identity else {
        return Ok(());
    };

    // Admin：generate 类接口仅面向 User（对齐 HTTP verify_user_role）。
    if role == ApiKeyRole::Admin {
        return Err(Status::permission_denied(
            t!("api.error.admin_cannot_perform").to_string(),
        ));
    }

    // User 角色但 key 无租户绑定：无法证明归属，fail-closed。
    let Some(key_workspace_id) = key_workspace_id else {
        tracing::warn!(
            event = "authz_user_key_without_workspace",
            "user-role key carries no workspace binding; denying generate access"
        );
        return Err(Status::permission_denied(
            t!("api.error.workspace_mismatch").to_string(),
        ));
    };

    // namespace → workspace 反查（NotFound / 基础设施失败两条出口分开处理）。
    let workspace = match handlers.get_workspace(namespace).await {
        Ok(Some(ws)) => ws,
        Ok(None) => {
            return Err(Status::not_found(
                t!("api.error.workspace_not_found").to_string(),
            ));
        }
        Err(e) => {
            tracing::error!(
                error = %e,
                namespace = %namespace,
                "workspace lookup failed during gRPC authorization"
            );
            // 同源消毒：基础设施失败收敛为 Internal + 固定文案
            return Err(sdforge::tonic::Status::internal("internal error"));
        }
    };

    let target_workspace_id = match uuid::Uuid::parse_str(&workspace.id) {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(
                error = %e,
                workspace_id = %workspace.id,
                "workspace row carries a non-UUID id"
            );
            return Err(Status::internal("internal error"));
        }
    };

    match authorize_workspace_access(&role, key_workspace_id, target_workspace_id).await {
        Ok(()) => Ok(()),
        // User 请求他人 namespace → permission_denied（对齐 HTTP 403
        // workspace_mismatch 同语义）。
        Err(CoreError::WorkspaceDisabled(_)) => Err(Status::permission_denied(
            t!("api.error.workspace_mismatch").to_string(),
        )),
        Err(e) => {
            // 其余拒绝变体（Anonymous 等，gRPC 正常路径不会注入）按
            // unauthenticated 处理，fail-closed。
            tracing::warn!(error = %e, "workspace authorization denied");
            Err(Status::unauthenticated(
                t!("api.error.auth_required").to_string(),
            ))
        }
    }
}

/// 认证拒绝的统一出口：先记入与 HTTP 中间件共享的按 IP 失败桶，
/// 再打一条与 HTTP 侧同 schema 的 `auth_failure` 审计日志（`reason` 机器
/// 可读、`client_ip`、掩码 `key_id_prefix`），最后返回调用方给定的 Status。
/// 三者缺一不可 —— 只返 Status 会让 gRPC 侧的暴力猜 key 行为既绕过限流、
/// 又在审计里隐身。日志文案复用 `log.server.middleware.api_key_auth.*`
/// 既有键（语义完全对应），避免在两个 locale 造出同义重复条目。
async fn reject(
    auth: &ApiKeyAuth,
    client_ip: &str,
    key_id_prefix: &str,
    reason: &str,
    log_message: &str,
    status: Status,
) -> Status {
    // 与 HTTP `unauthorized_response` 同源：每次认证拒绝都入桶，供后续请求累计判定。
    auth.record_auth_failure(client_ip).await;
    tracing::warn!(
        event = "auth_failure",
        reason = reason,
        client_ip = %client_ip,
        key_id_prefix = %key_id_prefix,
        "{}",
        log_message
    );
    status
}

/// `validate_key` miss 的判因结果（显式枚举，避免隐式约定 code 分配）。
enum KeyMiss {
    /// key 行存在但 `enabled = false`
    Disabled,
    /// key 行存在且启用，但绝对过期时间已过
    Expired,
    /// key 行存在且有效 ⇒ 是 secret 不符
    BadSecret,
    /// key 行不存在，或判因回查本身失败
    Unknown,
}

impl KeyMiss {
    async fn reject(&self, auth: &ApiKeyAuth, client_ip: &str, key_id: &str) -> Status {
        let (reason, status) = match self {
            // 身份可识别但被授权层拒绝 ⇒ permission_denied
            Self::Disabled => (
                "key_disabled",
                Status::permission_denied(CoreError::ApiKeyDisabled.to_string()),
            ),
            Self::Expired => (
                "key_expired",
                Status::permission_denied(CoreError::ApiKeyExpired.to_string()),
            ),
            // 凭证本身无效 ⇒ unauthenticated（文案不区分 key 是否存在，防探测有效 key_id）
            Self::BadSecret => (
                "bad_secret",
                Status::unauthenticated("invalid or unknown api key"),
            ),
            Self::Unknown => (
                "unknown_key",
                Status::unauthenticated("invalid or unknown api key"),
            ),
        };
        reject(
            auth,
            client_ip,
            &key_id.chars().take(8).collect::<String>(),
            reason,
            &t!("log.server.middleware.api_key_auth.invalid_credentials"),
            status,
        )
        .await
    }
}

/// 回查 key 行完成判因（规格）：HTTP 侧一律 401，故此处为唯一实现；
/// 禁用/过期文案复用 `CoreError::ApiKeyDisabled/ApiKeyExpired` i18n 条目。
///
/// 回查失败（DB 异常）时保守按 `unauthenticated` 拒绝：不能确认 key 状态
/// 就不得放行，也不凭猜谎报 `permission_denied`，同时 error 级上报，
/// 避免 DB 故障被伪装成「凭证无效」。
async fn classify_miss(auth: &ApiKeyAuth, key_id: &str, client_ip: &str) -> Status {
    let info = match auth.repo.get_api_key_by_id(key_id).await {
        Ok(info) => info,
        Err(e) => {
            tracing::error!(
                error = %e,
                event = "auth_failure",
                reason = "key_state_query_failed",
                client_ip = %client_ip,
                "failed to load api key state for auth failure classification"
            );
            return KeyMiss::Unknown.reject(auth, client_ip, key_id).await;
        }
    };

    let miss = match info {
        None => KeyMiss::Unknown,
        Some(info) => {
            if !info.enabled {
                KeyMiss::Disabled
            } else if info
                .expires_at
                .is_some_and(|at| at < OffsetDateTime::now_utc().naive_utc())
            {
                KeyMiss::Expired
            } else {
                KeyMiss::BadSecret
            }
        }
    };
    miss.reject(auth, client_ip, key_id).await
}

#[async_trait]
impl NebulaIdService for GrpcServer {
    type BatchGenerateStreamStream = ReceiverStream<Result<BatchGenerateStreamResponse, Status>>;

    async fn generate(
        &self,
        request: Request<GrpcGenerateRequest>,
    ) -> Result<Response<GrpcGenerateResponse>, Status> {
        let request = self.authenticate(request).await?;
        // 资源级授权：namespace 在消息体内，into_inner 前按借用读取。
        authorize_namespace(
            &self.handlers,
            auth_identity(&request),
            &request.get_ref().namespace,
        )
        .await?;
        let req = request.into_inner();
        let tag = req.tag.clone();

        let generate_req = GenerateRequest {
            workspace: req.namespace,
            group: tag.clone(),
            biz_tag: tag,
            algorithm: None,
        };

        match self.handlers.generate(generate_req).await {
            Ok(resp) => {
                let timestamp = rfc3339_to_unix_millis(&resp.timestamp);
                Ok(Response::new(GrpcGenerateResponse {
                    id: resp.id,
                    timestamp,
                    sequence: 0,
                    worker_id: 0,
                    algorithm: resp.algorithm,
                }))
            }
            // 错误消毒：变体同源映射 + 5xx 固定文案，不再明文回传
            Err(e) => Err(core_error_to_grpc_status(&e)),
        }
    }

    async fn batch_generate(
        &self,
        request: Request<GrpcBatchGenerateRequest>,
    ) -> Result<Response<GrpcBatchGenerateResponse>, Status> {
        let request = self.authenticate(request).await?;
        // 资源级授权：与 generate 同一判定点（into_inner 前）。
        authorize_namespace(
            &self.handlers,
            auth_identity(&request),
            &request.get_ref().namespace,
        )
        .await?;
        let req = request.into_inner();
        let tag = req.tag.clone();

        tracing::info!(
            "{}",
            t!("log.server.grpc.batch_generate_received", count = req.count)
        );

        // Validate batch size（错误消息与 HTTP 同源 i18n）
        if req.count == 0 {
            tracing::warn!(
                "{}",
                t!("log.server.grpc.batch_size_validation_failed_zero")
            );
            return Err(Status::invalid_argument(
                t!("api.error.handlers.id_handlers.batch_size_zero").to_string(),
            ));
        }
        // 上限唯一来源 = config.batch_generate.max_batch_size
        let max_batch_size = self.handlers.get_config_service().get_batch_max_size() as usize;
        if req.count > max_batch_size as i32 {
            tracing::warn!(
                "{}",
                t!(
                    "log.server.grpc.batch_size_validation_failed_exceeds_max",
                    count = req.count,
                    max = max_batch_size
                )
            );
            return Err(Status::invalid_argument(
                t!(
                    "api.error.handlers.id_handlers.batch_size_exceeds_max",
                    size = req.count,
                    max = max_batch_size
                )
                .to_string(),
            ));
        }

        tracing::info!(
            "{}",
            t!(
                "log.server.grpc.batch_size_validation_passed",
                count = req.count
            )
        );

        let batch_req = BatchGenerateRequest {
            workspace: req.namespace,
            group: tag.clone(),
            biz_tag: tag,
            size: Some(req.count as usize),
            algorithm: None,
        };

        match self.handlers.batch_generate(batch_req).await {
            Ok(resp) => {
                let timestamp = rfc3339_to_unix_millis(&resp.timestamp);
                let ids = resp
                    .ids
                    .into_iter()
                    .map(|id| GrpcGenerateResponse {
                        id,
                        timestamp,
                        sequence: 0,
                        worker_id: 0,
                        algorithm: resp.algorithm.clone(),
                    })
                    .collect();

                Ok(Response::new(GrpcBatchGenerateResponse { ids }))
            }
            // 错误消毒：变体同源映射 + 5xx 固定文案
            Err(e) => Err(core_error_to_grpc_status(&e)),
        }
    }

    async fn batch_generate_stream(
        &self,
        request: Request<sdforge::tonic::Streaming<BatchGenerateStreamRequest>>,
    ) -> Result<Response<Self::BatchGenerateStreamStream>, Status> {
        // request-init 先于流消费被校验，流式入口同样受保护
        let request = self.authenticate(request).await?;
        // 资源级授权：身份在 into_inner 前提取；namespace 是逐项字段，
        // 逐项判定在流任务内完成，拒绝以 Status 终止流（Admin/跨租户均如此）。
        let identity = auth_identity(&request);
        let mut stream = request.into_inner();
        let (tx, rx) = mpsc::channel(128);

        let handlers = self.handlers.clone();

        tokio::spawn(async move {
            while let Some(req) = stream.next().await {
                match req {
                    Ok(stream_req) => {
                        // 资源级授权：逐项 namespace 判定，拒绝以 Status 终止流。
                        if let Err(status) =
                            authorize_namespace(&handlers, identity.clone(), &stream_req.namespace)
                                .await
                        {
                            let _ = tx.send(Err(status)).await;
                            break;
                        }
                        let tag = stream_req.tag.clone();
                        let batch_req = BatchGenerateRequest {
                            workspace: stream_req.namespace,
                            group: tag.clone(),
                            biz_tag: tag,
                            size: Some(stream_req.count as usize),
                            algorithm: None,
                        };

                        match handlers.batch_generate(batch_req).await {
                            Ok(resp) => {
                                let timestamp = rfc3339_to_unix_millis(&resp.timestamp);
                                for id in resp.ids {
                                    let stream_resp = BatchGenerateStreamResponse {
                                        id: Some(GrpcGenerateResponse {
                                            id,
                                            timestamp,
                                            sequence: 0,
                                            worker_id: 0,
                                            algorithm: resp.algorithm.clone(),
                                        }),
                                    };

                                    if tx.send(Ok(stream_resp)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            // 错误消毒：业务失败以 Err(Status) 终止流（变体同源映射 + 5xx 固定文案）。
                            Err(e) => {
                                let _ = tx.send(Err(core_error_to_grpc_status(&e))).await;
                                break;
                            }
                        }
                    }
                    // 传输层读流失败：Status 本就是 gRPC 原生错误形态，原样终止流。
                    Err(status) => {
                        let _ = tx.send(Err(status)).await;
                        break;
                    }
                }
            }
        });

        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn parse(
        &self,
        request: Request<GrpcParseRequest>,
    ) -> Result<Response<GrpcParseResponse>, Status> {
        let request = self.authenticate(request).await?;
        let req = request.into_inner();

        let parse_req = ParseRequest {
            id: req.id.clone(),
            workspace: String::new(),
            group: String::new(),
            biz_tag: String::new(),
            algorithm: String::new(),
            attribution: None,
        };

        match self.handlers.parse(parse_req).await {
            Ok(resp) => {
                let timestamp = rfc3339_to_unix_millis(&resp.timestamp);
                let metadata: HashMap<String, String> = vec![
                    ("timestamp".to_string(), resp.metadata.timestamp.to_string()),
                    (
                        "datacenter_id".to_string(),
                        resp.metadata.datacenter_id.to_string(),
                    ),
                    ("worker_id".to_string(), resp.metadata.worker_id.to_string()),
                    ("sequence".to_string(), resp.metadata.sequence.to_string()),
                    ("algorithm".to_string(), resp.metadata.algorithm),
                    ("biz_tag".to_string(), resp.metadata.biz_tag),
                ]
                .into_iter()
                .collect();

                Ok(Response::new(GrpcParseResponse {
                    id: resp.original_id,
                    timestamp,
                    sequence: resp.metadata.sequence as i32,
                    worker_id: resp.metadata.worker_id as i32,
                    algorithm: resp.algorithm,
                    metadata,
                }))
            }
            // 错误消毒：parse 的 4xx（InvalidIdString 等）走同一变体映射表，
            // 消息截断策略与 HTTP 一致。
            Err(e) => Err(core_error_to_grpc_status(&e)),
        }
    }

    async fn health_check(
        &self,
        request: Request<HealthCheckRequest>,
    ) -> Result<Response<HealthCheckResponse>, Status> {
        // health_check 同样纳入认证（覆盖全部 RPC）；健康状态不依赖租户身份，
        // 认证通过即可，故丢弃 request。编排探针请改用 HTTP /health（公开端点）。
        self.authenticate(request).await?;
        let health = self.handlers.health().await;
        let status = if health.status == crate::server::models::HealthStatus::Healthy {
            v1::health_check_response::ServingStatus::Serving
        } else {
            v1::health_check_response::ServingStatus::NotServing
        };

        Ok(Response::new(HealthCheckResponse {
            status: status as i32,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::algorithm::AlgorithmRouter;
    use crate::core::config::Config;
    use crate::server::config::management::{ConfigManagementService, ConfigManager};
    use crate::server::config::HotReloadConfig;
    use crate::server::handlers::mock_generator::MockIdGenerator;
    use sdforge::tonic::codegen::Bytes;
    use std::sync::Arc;

    /// Build a GrpcServer wired to a MockIdGenerator + ConfigManager.
    fn create_test_grpc_server() -> GrpcServer {
        let config = Config::default();
        let hot_config = Arc::new(HotReloadConfig::new(
            config.clone(),
            "config/config.toml".to_string(),
        ));
        let algorithm_router = Arc::new(AlgorithmRouter::new(config, None));
        let config_service: Arc<dyn ConfigManagementService> =
            Arc::new(ConfigManager::new(hot_config, algorithm_router));
        let id_generator: Arc<dyn crate::core::algorithm::IdGenerator> =
            Arc::new(MockIdGenerator::new());
        let handlers = Arc::new(ApiHandlers::new(id_generator, config_service));
        GrpcServer::new(handlers)
    }

    // GrpcServer::new

    #[test]
    fn test_grpc_server_new() {
        let server = create_test_grpc_server();
        let _ = server;
    }

    // generate

    #[tokio::test]
    async fn test_generate_success() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            metadata: Default::default(),
        });
        let resp = server.generate(req).await;
        assert!(resp.is_ok(), "generate should succeed: {:?}", resp);
        let inner = resp.unwrap().into_inner();
        assert!(!inner.id.is_empty());
        assert_eq!(inner.algorithm, "segment");
        assert_eq!(inner.sequence, 0);
        assert_eq!(inner.worker_id, 0);
    }

    #[tokio::test]
    async fn test_generate_empty_namespace_returns_invalid_argument() {
        // MockIdGenerator 对空 workspace 返回 InvalidInput；4xx → InvalidArgument。
        let server = create_test_grpc_server();
        let req = Request::new(GrpcGenerateRequest {
            namespace: String::new(),
            tag: "test-tag".to_string(),
            metadata: Default::default(),
        });
        let resp = server.generate(req).await;
        assert!(resp.is_err());
        let err = resp.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn test_generate_maps_namespace_and_tag() {
        // namespace→workspace、tag→group/biz_tag 映射由请求构造保证，此处验证整体成功。
        let server = create_test_grpc_server();
        let req = Request::new(GrpcGenerateRequest {
            namespace: "mapped-ns".to_string(),
            tag: "mapped-tag".to_string(),
            metadata: Default::default(),
        });
        let resp = server.generate(req).await.unwrap().into_inner();
        // ID should be non-empty (MockIdGenerator generates u128 IDs).
        assert!(!resp.id.is_empty());
    }

    // batch_generate

    #[tokio::test]
    async fn test_batch_generate_success() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 5,
            metadata: Default::default(),
        });
        let resp = server.batch_generate(req).await;
        assert!(resp.is_ok(), "batch_generate should succeed: {:?}", resp);
        let inner = resp.unwrap().into_inner();
        assert_eq!(inner.ids.len(), 5);
        for id in &inner.ids {
            assert!(!id.id.is_empty());
            assert_eq!(id.algorithm, "segment");
        }
    }

    #[tokio::test]
    async fn test_batch_generate_count_one_boundary() {
        // Lower boundary: count=1 should succeed.
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 1,
            metadata: Default::default(),
        });
        let resp = server.batch_generate(req).await.unwrap().into_inner();
        assert_eq!(resp.ids.len(), 1);
    }

    #[tokio::test]
    async fn test_batch_generate_count_100_boundary() {
        // Upper boundary: count=100 should succeed.
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 100,
            metadata: Default::default(),
        });
        let resp = server.batch_generate(req).await.unwrap().into_inner();
        assert_eq!(resp.ids.len(), 100);
    }

    #[tokio::test]
    async fn test_batch_generate_zero_count_returns_invalid_argument() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 0,
            metadata: Default::default(),
        });
        let err = server.batch_generate(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
        assert!(err.message().contains("zero"));
    }

    #[tokio::test]
    async fn test_batch_generate_exceeds_max_101_returns_invalid_argument() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 101,
            metadata: Default::default(),
        });
        let err = server.batch_generate(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
        assert!(err.message().contains("exceeds maximum"));
    }

    #[tokio::test]
    async fn test_batch_generate_huge_count_returns_invalid_argument() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "test-ns".to_string(),
            tag: "test-tag".to_string(),
            count: 1000,
            metadata: Default::default(),
        });
        let err = server.batch_generate(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn test_batch_generate_empty_namespace_returns_invalid_argument() {
        // InvalidInput 属 4xx → InvalidArgument。
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: String::new(),
            tag: "test-tag".to_string(),
            count: 5,
            metadata: Default::default(),
        });
        let err = server.batch_generate(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn test_batch_generate_maps_namespace_and_tag() {
        // 有效请求成功即隐含映射成立（mock 仅空 workspace 报错）。
        let server = create_test_grpc_server();
        let req = Request::new(GrpcBatchGenerateRequest {
            namespace: "mapped-ns".to_string(),
            tag: "mapped-tag".to_string(),
            count: 3,
            metadata: Default::default(),
        });
        let resp = server.batch_generate(req).await.unwrap().into_inner();
        assert_eq!(resp.ids.len(), 3);
        for id in &resp.ids {
            assert!(!id.id.is_empty());
        }
    }

    // parse

    #[tokio::test]
    async fn test_parse_valid_numeric_id() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcParseRequest {
            id: "12345".to_string(),
        });
        let resp = server.parse(req).await;
        assert!(resp.is_ok(), "parse should succeed: {:?}", resp);
        let inner = resp.unwrap().into_inner();
        assert_eq!(inner.id, "12345");
        assert!(inner.metadata.contains_key("timestamp"));
        assert!(inner.metadata.contains_key("algorithm"));
    }

    #[tokio::test]
    async fn test_parse_invalid_id_returns_invalid_argument() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcParseRequest {
            id: "not-a-valid-id".to_string(),
        });
        let err = server.parse(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn test_parse_empty_id_returns_invalid_argument() {
        let server = create_test_grpc_server();
        let req = Request::new(GrpcParseRequest { id: String::new() });
        let err = server.parse(req).await.unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::InvalidArgument);
    }

    // health_check

    #[tokio::test]
    async fn test_health_check_returns_serving() {
        // MockIdGenerator.health_check 返回 Healthy ⇒ 上报 Serving。
        let server = create_test_grpc_server();
        let req = Request::new(HealthCheckRequest {
            service: String::new(),
        });
        let resp = server.health_check(req).await.unwrap().into_inner();
        assert_eq!(
            resp.status,
            v1::health_check_response::ServingStatus::Serving as i32
        );
    }

    // peer_ip（认证失败按直连 IP 归因的前置能力）

    #[test]
    fn test_peer_ip_reads_connect_info_injected_by_tonic_transport() {
        // tonic 0.14 transport server 用 ConnectInfoLayer 把 TcpConnectInfo
        // 注入 request extensions；这里手工注入同一类型，验证 peer_ip 取的是
        // 该真实扩展（而非自造字段或元数据）。
        let mut req = Request::new(HealthCheckRequest {
            service: String::new(),
        });
        req.extensions_mut()
            .insert(sdforge::tonic::transport::server::TcpConnectInfo {
                local_addr: None,
                remote_addr: Some("203.0.113.7:5555".parse().unwrap()),
            });
        // 只取 IP：端口每次连接都变，归因桶必须按主机聚合
        assert_eq!(peer_ip(&req), "203.0.113.7");
    }

    #[test]
    fn test_peer_ip_falls_back_to_unknown_without_transport() {
        // 无 ConnectInfo（单测直调 / 非 TCP 传输）时兜底 "unknown"，与 HTTP 侧
        // get_client_ip 兜底语义一致，不伪造地址。
        let req = Request::new(HealthCheckRequest {
            service: String::new(),
        });
        assert_eq!(peer_ip(&req), "unknown");
    }

    // 认证路径：authenticate / reject / classify_miss

    use crate::core::database::{
        ApiKey, ApiKeyInfo, ApiKeyRepository, ApiKeyRole as DbRole, AuthenticatedKey,
    };
    use uuid::Uuid;

    /// 认证路径专用 stub 仓储：`validate_api_key` / `get_api_key_by_id`
    /// 返回预置值，其余读写一律空值（authenticate 仅消费这两条）。
    #[derive(Clone)]
    struct AuthStubRepo {
        validated: Option<AuthenticatedKey>,
        row: Option<ApiKeyInfo>,
    }

    impl AuthStubRepo {
        fn accepting(role: DbRole, workspace_id: Option<Uuid>) -> Self {
            Self {
                validated: Some(AuthenticatedKey {
                    workspace_id,
                    role,
                    used_previous_credential: false,
                }),
                row: None,
            }
        }

        fn with_row(row: Option<ApiKeyInfo>) -> Self {
            Self {
                validated: None,
                row,
            }
        }
    }

    fn stub_row(enabled: bool, expires_at: Option<PrimitiveDateTime>) -> ApiKeyInfo {
        ApiKey {
            id: Uuid::new_v4(),
            key_id: "stub-key".to_string(),
            key_prefix: "nino_".to_string(),
            role: DbRole::User,
            workspace_id: None,
            name: "stub".to_string(),
            description: None,
            rate_limit: 1000,
            enabled,
            expires_at,
            last_used_at: None,
            created_at: OffsetDateTime::now_utc().naive_utc(),
        }
    }

    #[async_trait::async_trait]
    impl ApiKeyRepository for AuthStubRepo {
        async fn create_api_key(
            &self,
            _request: &crate::core::database::CreateApiKeyRequest,
        ) -> crate::core::types::Result<crate::core::database::ApiKeyWithSecret> {
            Err(crate::core::types::CoreError::InternalError("stub".into()))
        }
        async fn get_api_key_by_id(
            &self,
            _key_id: &str,
        ) -> crate::core::types::Result<Option<ApiKeyInfo>> {
            Ok(self.row.clone())
        }
        async fn validate_api_key(
            &self,
            _key_id: &str,
            _key_secret: &str,
        ) -> crate::core::types::Result<Option<AuthenticatedKey>> {
            Ok(self.validated.clone())
        }
        async fn list_api_keys(
            &self,
            _workspace_id: Uuid,
            _limit: Option<u32>,
            _offset: Option<u32>,
        ) -> crate::core::types::Result<Vec<ApiKeyInfo>> {
            Ok(vec![])
        }
        async fn delete_api_key(&self, _id: Uuid) -> crate::core::types::Result<()> {
            Ok(())
        }
        async fn revoke_api_key(&self, _id: Uuid) -> crate::core::types::Result<()> {
            Ok(())
        }
        async fn update_last_used(&self, _id: Uuid) -> crate::core::types::Result<()> {
            Ok(())
        }
        async fn get_admin_api_key(
            &self,
            _workspace_id: Uuid,
        ) -> crate::core::types::Result<Option<ApiKeyInfo>> {
            Ok(None)
        }
        async fn count_api_keys(&self, _workspace_id: Uuid) -> crate::core::types::Result<u64> {
            Ok(0)
        }
        async fn find_api_key_by_row_id(
            &self,
            _id: Uuid,
        ) -> crate::core::types::Result<Option<ApiKeyInfo>> {
            Ok(None)
        }
        async fn count_admin_keys(&self) -> crate::core::types::Result<u64> {
            Ok(0)
        }
        async fn rotate_api_key(
            &self,
            _key_id: &str,
            _grace_period_seconds: u64,
        ) -> crate::core::types::Result<crate::core::database::ApiKeyWithSecret> {
            Err(crate::core::types::CoreError::InternalError("stub".into()))
        }
        async fn get_keys_older_than(
            &self,
            _age_threshold_days: i64,
        ) -> crate::core::types::Result<Vec<ApiKeyInfo>> {
            Ok(vec![])
        }
    }

    /// 构造启用认证的 GrpcServer（stub 仓储）。
    fn auth_grpc_server(repo: AuthStubRepo, enabled: bool) -> GrpcServer {
        let config = Config::default();
        let hot_config = Arc::new(HotReloadConfig::new(
            config.clone(),
            "config/config.toml".to_string(),
        ));
        let algorithm_router = Arc::new(AlgorithmRouter::new(config, None));
        let config_service: Arc<dyn ConfigManagementService> =
            Arc::new(ConfigManager::new(hot_config, algorithm_router));
        let id_generator: Arc<dyn crate::core::algorithm::IdGenerator> =
            Arc::new(MockIdGenerator::new());
        let handlers = Arc::new(ApiHandlers::new(id_generator, config_service));
        let auth = Arc::new(ApiKeyAuth::new(Arc::new(repo), enabled));
        GrpcServer::with_auth(handlers, auth)
    }

    /// 携带 `ApiKey key:secret` 头（解析器支持的明文格式，免 base64）。
    fn generate_req_with_auth(value: Option<&str>) -> Request<GrpcGenerateRequest> {
        let mut req = Request::new(GrpcGenerateRequest {
            namespace: "auth-ns".to_string(),
            tag: "t".to_string(),
            metadata: Default::default(),
        });
        if let Some(v) = value {
            req.metadata_mut()
                .insert("authorization", v.parse().unwrap());
        }
        req
    }

    /// auth.enabled=false：降级放行（对齐 HTTP Anonymous 语义）。
    #[tokio::test]
    async fn test_authenticate_disabled_passes_through() {
        let server = auth_grpc_server(AuthStubRepo::accepting(DbRole::User, None), false);
        assert!(server
            .authenticate(generate_req_with_auth(None))
            .await
            .is_ok());
    }

    /// 启用认证但缺 authorization metadata → unauthenticated。
    #[tokio::test]
    async fn test_authenticate_missing_metadata_rejected() {
        let server = auth_grpc_server(AuthStubRepo::accepting(DbRole::User, None), true);
        let err = server
            .authenticate(generate_req_with_auth(None))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::Unauthenticated);
    }

    /// 启用认证但 authorization 格式非法 → unauthenticated。
    #[tokio::test]
    async fn test_authenticate_unsupported_format_rejected() {
        let server = auth_grpc_server(AuthStubRepo::accepting(DbRole::User, None), true);
        let err = server
            .authenticate(generate_req_with_auth(Some("Bearer whatever")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::Unauthenticated);
    }

    /// 启用认证且凭证有效 → 放行并注入身份扩展。
    #[tokio::test]
    async fn test_authenticate_valid_credentials_injects_identity() {
        let ws = Uuid::new_v4();
        let server = auth_grpc_server(AuthStubRepo::accepting(DbRole::User, Some(ws)), true);
        let req = server
            .authenticate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .expect("有效凭证必须放行");
        assert_eq!(
            req.extensions().get::<ApiKeyRole>(),
            Some(&ApiKeyRole::User)
        );
        assert_eq!(req.extensions().get::<Option<Uuid>>(), Some(&Some(ws)));
    }

    /// 凭证无效且回查不到 key 行 → unauthenticated（unknown_key）。
    #[tokio::test]
    async fn test_authenticate_invalid_credentials_unknown_key() {
        let server = auth_grpc_server(AuthStubRepo::with_row(None), true);
        let err = server
            .authenticate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::Unauthenticated);
    }

    /// 凭证无效但 key 行被禁用 → permission_denied（key_disabled）。
    #[tokio::test]
    async fn test_authenticate_disabled_key_permission_denied() {
        let server = auth_grpc_server(AuthStubRepo::with_row(Some(stub_row(false, None))), true);
        let err = server
            .authenticate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::PermissionDenied);
    }

    /// 凭证无效但 key 行已过期 → permission_denied（key_expired）。
    #[tokio::test]
    async fn test_authenticate_expired_key_permission_denied() {
        let past = OffsetDateTime::now_utc().naive_utc() - Duration::days(1);
        let server = auth_grpc_server(
            AuthStubRepo::with_row(Some(stub_row(true, Some(past)))),
            true,
        );
        let err = server
            .authenticate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::PermissionDenied);
    }

    /// 凭证无效但 key 行有效 → bad_secret（unauthenticated）。
    #[tokio::test]
    async fn test_authenticate_bad_secret_unauthenticated() {
        let future = OffsetDateTime::now_utc().naive_utc() + Duration::days(1);
        let server = auth_grpc_server(
            AuthStubRepo::with_row(Some(stub_row(true, Some(future)))),
            true,
        );
        let err = server
            .authenticate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::Unauthenticated);
    }

    // 资源级授权：authorize_namespace（经 generate 入口）

    /// Admin key 调 generate 类接口 → permission_denied（仅面向 User）。
    #[tokio::test]
    async fn test_generate_admin_key_permission_denied() {
        let server = auth_grpc_server(
            AuthStubRepo::accepting(DbRole::Admin, Some(Uuid::new_v4())),
            true,
        );
        let err = server
            .generate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::PermissionDenied);
    }

    /// User key 无租户绑定 → permission_denied（fail-closed，无法证明归属）。
    #[tokio::test]
    async fn test_generate_user_key_without_workspace_permission_denied() {
        let server = auth_grpc_server(AuthStubRepo::accepting(DbRole::User, None), true);
        let err = server
            .generate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::PermissionDenied);
    }

    /// User key 有租户绑定但反查失败（无仓储）→ internal（固定文案，不透出内部错误）。
    #[tokio::test]
    async fn test_generate_user_key_workspace_lookup_failure_internal() {
        let server = auth_grpc_server(
            AuthStubRepo::accepting(DbRole::User, Some(Uuid::new_v4())),
            true,
        );
        let err = server
            .generate(generate_req_with_auth(Some("ApiKey k:s")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), sdforge::tonic::Code::Internal);
    }

    // ===== 覆盖率攻坚补充（2026-11-17）：batch_generate_stream 流式契约 =====

    /// 手工构造 gRPC 流式请求体：每条消息按 gRPC 帧格式封装
    /// （1B 压缩标志 + 4B 大端长度 + prost payload）。
    fn grpc_frame(msg: &BatchGenerateStreamRequest) -> Result<Bytes, sdforge::prost::EncodeError> {
        use sdforge::prost::Message as _;
        let payload = msg.encode_to_vec();
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.push(0u8); // 压缩标志：未压缩
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        Ok(Bytes::from(frame))
    }

    /// 构造携带若干流式请求的 tonic Streaming（服务端解码方向）。
    fn make_streaming_request(
        msgs: Vec<BatchGenerateStreamRequest>,
    ) -> Request<sdforge::tonic::codec::Streaming<BatchGenerateStreamRequest>> {
        use http_body_util::StreamBody;
        use sdforge::tonic::body::Body as TonicBody;
        use sdforge::tonic::codec::Streaming;
        use tonic_prost::ProstDecoder;

        let frames = msgs
            .iter()
            .map(grpc_frame)
            .collect::<Result<Vec<_>, _>>()
            .expect("prost encode must not fail");
        let body =
            TonicBody::new(StreamBody::new(tokio_stream::iter(frames.into_iter().map(
                |f| Ok::<_, std::convert::Infallible>(http_body::Frame::data(f)),
            ))));
        let decoder: ProstDecoder<BatchGenerateStreamRequest> =
            ProstDecoder::new(Default::default());
        Request::new(Streaming::new_request(decoder, body, None, None))
    }

    /// 流式批量：两条请求（count=3 / count=2）逐帧解码、逐项以流回吐，
    /// 总 ID 数 = 两帧 count 之和，每项携带 algorithm 且非空 id。
    #[tokio::test]
    async fn test_batch_generate_stream_multi_frame_success() {
        let server = create_test_grpc_server();
        let resp = server
            .batch_generate_stream(make_streaming_request(vec![
                BatchGenerateStreamRequest {
                    namespace: "stream-ns".to_string(),
                    tag: "t1".to_string(),
                    count: 3,
                    metadata: Default::default(),
                },
                BatchGenerateStreamRequest {
                    namespace: "stream-ns".to_string(),
                    tag: "t2".to_string(),
                    count: 2,
                    metadata: Default::default(),
                },
            ]))
            .await
            .expect("stream entry must be accepted");
        let mut total = 0usize;
        let mut stream = resp.into_inner();
        while let Some(item) = stream.next().await {
            let frame = item.expect("per-item frame must be Ok");
            let id = frame.id.expect("每项必须携带 id（逐项流式回吐契约）");
            assert!(!id.id.is_empty());
            assert_eq!(id.algorithm, "segment");
            total += 1;
        }
        assert_eq!(total, 5, "两帧 count(3+2) 的 ID 必须逐项全部回吐");
    }

    /// 流式批量业务失败臂：非法 count（0）→ 业务错误以 Err(Status) 终止流
    /// （变体同源映射到 gRPC 状态码）。
    #[tokio::test]
    async fn test_batch_generate_stream_business_error_terminates_stream_with_status() {
        let server = create_test_grpc_server();
        let resp = server
            .batch_generate_stream(make_streaming_request(vec![BatchGenerateStreamRequest {
                namespace: "stream-ns".to_string(),
                tag: "bad".to_string(),
                count: 0, // 触发 validate/business 错误
                metadata: Default::default(),
            }]))
            .await
            .expect("流入口本身应接受请求（错误在流内传递）");
        let mut saw_err = None;
        let mut stream = resp.into_inner();
        while let Some(item) = stream.next().await {
            if let Err(status) = item {
                saw_err = Some(status);
                break;
            }
        }
        let status = saw_err.expect("count=0 必须以 Err(Status) 终止流");
        assert_ne!(
            status.code(),
            sdforge::tonic::Code::Ok,
            "错误帧状态码不得为 Ok"
        );
    }

    /// 流式批量空流臂：零帧请求 → 流直接结束，不产生任何响应项（spawn 任务自然退出）。
    #[tokio::test]
    async fn test_batch_generate_stream_empty_input_yields_empty_stream() {
        let server = create_test_grpc_server();
        let resp = server
            .batch_generate_stream(make_streaming_request(vec![]))
            .await
            .expect("空流入口应正常接受");
        let mut count = 0usize;
        let mut stream = resp.into_inner();
        while stream.next().await.is_some() {
            count += 1;
        }
        assert_eq!(count, 0, "空输入流不得产生任何响应项");
    }

    // ===== 覆盖率攻坚补充（2026-11-17）：AuthStubRepo 全臂驱动 =====

    /// AuthStubRepo 的全部仓储方法逐一驱动（validate/get 之外此前零调用）。
    #[tokio::test]
    async fn test_auth_stub_repo_all_repository_methods_driven() {
        let repo = AuthStubRepo::accepting(DbRole::User, Some(Uuid::new_v4()));

        // get_api_key_by_id：row=None → None
        assert!(repo.get_api_key_by_id("any").await.unwrap().is_none());
        // validate：validated 桩 → Some
        let got = repo.validate_api_key("k", "s").await.unwrap();
        assert!(got.is_some(), "accepting 桩必须放行");

        // list：空 vec
        assert!(repo
            .list_api_keys(Uuid::new_v4(), Some(10), Some(0))
            .await
            .unwrap()
            .is_empty());
        // delete/revoke/update_last_used：恒 Ok
        let id = Uuid::new_v4();
        repo.delete_api_key(id).await.unwrap();
        repo.revoke_api_key(id).await.unwrap();
        repo.update_last_used(id).await.unwrap();
        // admin 守卫面
        assert!(repo
            .get_admin_api_key(Uuid::new_v4())
            .await
            .unwrap()
            .is_none());
        assert_eq!(repo.count_api_keys(Uuid::new_v4()).await.unwrap(), 0);
        assert!(repo.find_api_key_by_row_id(id).await.unwrap().is_none());
        assert_eq!(repo.count_admin_keys().await.unwrap(), 0);
        // rotate：显性失败
        let rotated = repo
            .rotate_api_key("k", 300)
            .await
            .expect_err("stub rotate 必须显性失败");
        assert!(matches!(
            rotated,
            crate::core::types::CoreError::InternalError(_)
        ));
        // get_keys_older_than：空 vec
        assert!(repo.get_keys_older_than(30).await.unwrap().is_empty());

        // 带行构造：get_api_key_by_id 返回行
        let with_row = AuthStubRepo {
            validated: None,
            row: Some(stub_row(true, None)),
        };
        let row = with_row
            .get_api_key_by_id("stub-key")
            .await
            .unwrap()
            .expect("带行桩必须返回行");
        assert_eq!(row.key_id, "stub-key");
        assert!(row.enabled);
    }
}
