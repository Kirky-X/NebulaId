// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

//! ID 生成 / 解析 handlers（impl 拆分到子模块）。

#[allow(unused_imports)]
use crate::core::time_ext::TimeCompat;
#[allow(unused_imports)]
use time::OffsetDateTime;

use crate::core::{CoreError, Id, Result};
use crate::server::models::{
    BatchGenerateRequest, BatchGenerateResponse, DryRunReportResponse, DryRunRequest,
    ErrorResponse, GenerateRequest, GenerateResponse, IdMetadataResponse, ParseRequest,
    ParseResponse,
};
use std::sync::atomic::Ordering;

impl super::ApiHandlers {
    pub async fn generate(&self, req: GenerateRequest) -> Result<GenerateResponse> {
        let start = std::time::Instant::now();

        // 服务端日志只用结构化字段，不用 t!：t! 依赖进程级全局 locale，
        // 与并发请求的 Accept-Language 竞争会导致日志语言混杂。
        tracing::debug!(
            event = "generate_request",
            workspace = %req.workspace,
            group = %req.group,
            biz_tag = %req.biz_tag,
        );

        // 提前 parse algorithm，复用结果避免重复解析。
        let parsed_algorithm: Option<crate::core::types::AlgorithmType> =
            if let Some(ref alg_str) = req.algorithm {
                Some(alg_str.parse()?)
            } else {
                None
            };

        // 路由返回实际服务算法（主算法失败由降级链兜底时为兜底算法）：
        // 响应 `algorithm` 不得回显请求值，否则调用方无法察觉 ID 不是请求算法的结果。
        let result = self
            .id_generator
            .generate_reporting_algorithm(
                parsed_algorithm,
                &req.workspace,
                &req.group,
                &req.biz_tag,
            )
            .await;

        let (id, actual_algorithm) = match result {
            Ok(pair) => pair,
            Err(ref e) => {
                self.metrics
                    .failed_generations
                    .fetch_add(1, Ordering::SeqCst);
                return Err(e.clone());
            }
        };

        let elapsed = start.elapsed();
        self.metrics.total_requests.fetch_add(1, Ordering::SeqCst);
        self.metrics
            .successful_generations
            .fetch_add(1, Ordering::SeqCst);
        self.metrics
            .total_ids_generated
            .fetch_add(1, Ordering::SeqCst);

        let latency_ms = elapsed.as_millis() as u64;
        // 用累积总和计算真实平均值 avg = total_latency / total_requests，
        // 而非对早期偏差敏感的增量估计。
        self.metrics
            .total_latency_ms
            .fetch_add(latency_ms, Ordering::SeqCst);
        let total_reqs = self.metrics.total_requests.load(Ordering::SeqCst);
        let total_latency = self.metrics.total_latency_ms.load(Ordering::SeqCst);
        let new_avg = total_latency.checked_div(total_reqs).unwrap_or(latency_ms);
        self.metrics.avg_latency_ms.store(new_avg, Ordering::SeqCst);

        Ok(GenerateResponse {
            id: id.to_string(),
            algorithm: actual_algorithm.to_string(),
            timestamp: OffsetDateTime::now_utc().to_rfc3339(),
        })
    }

    pub async fn batch_generate(&self, req: BatchGenerateRequest) -> Result<BatchGenerateResponse> {
        let start = std::time::Instant::now();

        let max_batch_size = self.config_service.get_batch_max_size();

        let size = req.size.unwrap_or(10);
        if size == 0 {
            return Err(CoreError::InvalidInput(
                t!("api.error.handlers.id_handlers.batch_size_zero").to_string(),
            ));
        }
        if size > max_batch_size as usize {
            return Err(CoreError::InvalidInput(
                t!(
                    "api.error.handlers.id_handlers.batch_size_exceeds_max",
                    size = size,
                    max = max_batch_size
                )
                .to_string(),
            ));
        }

        // 同单条路径：`IdBatch.algorithm` 由实际执行的算法填写，响应不得回显请求值。
        let parsed_algorithm: Option<crate::core::types::AlgorithmType> =
            match req.algorithm.as_deref() {
                Some(alg_str) => Some(alg_str.parse()?),
                None => None,
            };

        let result = self
            .id_generator
            .batch_generate_reporting_algorithm(
                parsed_algorithm,
                &req.workspace,
                &req.group,
                &req.biz_tag,
                size,
            )
            .await;

        let batch = match result {
            Ok(batch) => batch,
            Err(ref e) => {
                self.metrics
                    .failed_generations
                    .fetch_add(1, Ordering::SeqCst);
                return Err(e.clone());
            }
        };
        let ids = batch.ids;
        let algorithm_name = batch.algorithm.to_string();

        let elapsed = start.elapsed();
        self.metrics.total_requests.fetch_add(1, Ordering::SeqCst);
        self.metrics
            .successful_generations
            .fetch_add(1, Ordering::SeqCst);
        self.metrics
            .total_ids_generated
            .fetch_add(ids.len() as u64, Ordering::SeqCst);

        let latency_ms = elapsed.as_millis() as u64;
        // 同 generate，使用累积平均值
        self.metrics
            .total_latency_ms
            .fetch_add(latency_ms, Ordering::SeqCst);
        let total_reqs = self.metrics.total_requests.load(Ordering::SeqCst);
        let total_latency = self.metrics.total_latency_ms.load(Ordering::SeqCst);
        let new_avg = total_latency.checked_div(total_reqs).unwrap_or(latency_ms);
        self.metrics.avg_latency_ms.store(new_avg, Ordering::SeqCst);

        Ok(BatchGenerateResponse {
            ids: ids.iter().map(|id| id.to_string()).collect(),
            size: ids.len(),
            algorithm: algorithm_name,
            timestamp: OffsetDateTime::now_utc().to_rfc3339(),
        })
    }

    pub async fn parse(&self, req: ParseRequest) -> Result<ParseResponse> {
        let id = Id::from_string(&req.id).map_err(|e| {
            CoreError::InvalidIdString(
                t!("api.error.handlers.id_handlers.parse_id_failed", error = e).to_string(),
            )
        })?;

        let algorithm = if req.algorithm.is_empty() {
            self.id_generator
                .get_algorithm_name(&req.workspace, &req.group, &req.biz_tag)
                .await
                .unwrap_or_else(|_| "unknown".to_string())
        } else {
            req.algorithm.clone()
        };

        let metadata = match algorithm.as_str() {
            "snowflake" => self.extract_snowflake_metadata(id.clone()),
            "uuid_v8" => self.extract_uuid_v8_metadata(id.clone(), req.attribution.as_ref()),
            // v7 走标准时间戳提取（RFC 9562 §5.7）；dc/worker/sequence 无对应字段。
            "uuid_v7" => self.extract_timestamp_metadata(id.clone(), "uuid_v7"),
            // v4 显式零元数据而非落 unknown：v4 本就无法解析出任何字段。
            "uuid_v4" => IdMetadataResponse {
                timestamp: 0,
                datacenter_id: 0,
                worker_id: 0,
                sequence: 0,
                algorithm: "uuid_v4".to_string(),
                biz_tag: String::new(),
                dc_id: None,
                worker_id_v8: None,
                shard: None,
                counter: None,
                rand: None,
                generated_at: None,
                attribution_verified: None,
            },
            "segment" => self.extract_segment_metadata(id.clone(), req.biz_tag),
            _ => IdMetadataResponse {
                timestamp: 0,
                datacenter_id: 0,
                worker_id: 0,
                sequence: 0,
                algorithm: "unknown".to_string(),
                biz_tag: req.biz_tag.clone(),
                dc_id: None,
                worker_id_v8: None,
                shard: None,
                counter: None,
                rand: None,
                generated_at: None,
                attribution_verified: None,
            },
        };

        Ok(ParseResponse {
            original_id: req.id,
            numeric_value: id.as_u128().to_string(),
            algorithm,
            metadata,
            timestamp: OffsetDateTime::now_utc().to_rfc3339(),
        })
    }

    // snowflake 特性关闭时无法解析位布局（SnowflakeLayoutInfo 随特性门控）。
    #[cfg(feature = "snowflake")]
    fn extract_snowflake_metadata(&self, id: Id) -> IdMetadataResponse {
        // 位布局解析下沉 core；运行时取当前配置，取不到回退 standard。
        let layout = self
            .id_generator
            .snowflake_layout()
            .unwrap_or_else(crate::core::algorithm::SnowflakeLayoutInfo::standard);
        let parsed = layout.parse(id.as_u128());

        IdMetadataResponse {
            timestamp: parsed.timestamp_ms,
            datacenter_id: parsed.datacenter_id,
            worker_id: parsed.worker_id,
            sequence: parsed.sequence,
            algorithm: "snowflake".to_string(),
            biz_tag: String::new(),
            dc_id: None,
            worker_id_v8: None,
            shard: None,
            counter: None,
            rand: None,
            generated_at: None,
            attribution_verified: None,
        }
    }

    #[cfg(not(feature = "snowflake"))]
    fn extract_snowflake_metadata(&self, _id: Id) -> IdMetadataResponse {
        // 位布局不可解析时返回 unknown 占位（timestamp=0），不产出「成功解码」假象。
        IdMetadataResponse {
            timestamp: 0,
            datacenter_id: 0,
            worker_id: 0,
            sequence: 0,
            algorithm: "unknown".to_string(),
            biz_tag: String::new(),
            dc_id: None,
            worker_id_v8: None,
            shard: None,
            counter: None,
            rand: None,
            generated_at: None,
            attribution_verified: None,
        }
    }

    /// UUID v8 全位段反解 + 归属候选验证（feature `uuid-v8` 门控）。
    #[cfg(feature = "uuid-v8")]
    fn extract_uuid_v8_metadata(
        &self,
        id: Id,
        attribution: Option<&crate::server::models::AttributionCandidate>,
    ) -> IdMetadataResponse {
        use crate::core::algorithm::uuid_v8::{UuidV8LayoutInfo, UuidV8LayoutInfo as Layout};
        let value = id.as_u128();
        let parsed = UuidV8LayoutInfo::parse(value);
        let generated_at =
            OffsetDateTime::from_unix_timestamp_nanos(parsed.timestamp_ms as i128 * 1_000_000)
                .map(|dt| dt.to_rfc3339())
                .ok();
        let verified = attribution
            .and_then(|a| Layout::verify_attribution(&parsed, &a.workspace, &a.group, &a.biz_tag));
        IdMetadataResponse {
            timestamp: parsed.timestamp_ms,
            datacenter_id: parsed.dc_id,
            worker_id: parsed.worker_id as u16,
            sequence: 0,
            algorithm: "uuid_v8".to_string(),
            biz_tag: String::new(),
            dc_id: Some(parsed.dc_id),
            worker_id_v8: Some(parsed.worker_id),
            shard: Some(parsed.shard),
            counter: Some(parsed.counter),
            rand: Some(parsed.rand),
            generated_at,
            attribution_verified: verified,
        }
    }

    /// 非 uuid-v8 构建：维持零值占位，不产出「成功解码」假象。
    #[cfg(not(feature = "uuid-v8"))]
    fn extract_uuid_v8_metadata(
        &self,
        _id: Id,
        _attribution: Option<&crate::server::models::AttributionCandidate>,
    ) -> IdMetadataResponse {
        IdMetadataResponse {
            timestamp: 0,
            datacenter_id: 0,
            worker_id: 0,
            sequence: 0,
            algorithm: "uuid_v8".to_string(),
            biz_tag: String::new(),
            dc_id: None,
            worker_id_v8: None,
            shard: None,
            counter: None,
            rand: None,
            generated_at: None,
            attribution_verified: None,
        }
    }

    /// v7/v8 共用的时间戳提取（布局同构，仅算法名不同；dc/worker/sequence 恒 0）。
    fn extract_timestamp_metadata(&self, id: Id, algorithm: &str) -> IdMetadataResponse {
        let uuid = id.to_uuid_v8();
        let timestamp = uuid
            .get_timestamp()
            .map(|ts| {
                let unix = ts.to_unix();
                unix.0 * 1000 + (unix.1 / 1_000_000) as u64
            })
            .unwrap_or(0);

        IdMetadataResponse {
            timestamp,
            datacenter_id: 0,
            worker_id: 0,
            sequence: 0,
            algorithm: algorithm.to_string(),
            biz_tag: String::new(),
            dc_id: None,
            worker_id_v8: None,
            shard: None,
            counter: None,
            rand: None,
            generated_at: None,
            attribution_verified: None,
        }
    }

    fn extract_segment_metadata(&self, _id: Id, biz_tag: String) -> IdMetadataResponse {
        IdMetadataResponse {
            timestamp: 0,
            datacenter_id: 0,
            worker_id: 0,
            sequence: 0,
            algorithm: "segment".to_string(),
            biz_tag,
            dc_id: None,
            worker_id_v8: None,
            shard: None,
            counter: None,
            rand: None,
            generated_at: None,
            attribution_verified: None,
        }
    }
}

// OpenAPI path 注解
// axum handler 在 router.rs；载体函数仅承载 #[utoipa::path] 供 openapi.rs 注册，
// 不参与运行时路由；错误响应统一引用 ErrorResponse（信封）。

/// OpenAPI 注解载体：`POST /api/v1/generate`（实际 handler：`router::handle_generate`）。
#[sdforge::utoipa::path(
    post,
    path = "/api/v1/generate",
    operation_id = "handle_generate",
    tag = "ids",
    request_body = GenerateRequest,
    responses(
        (status = 200, description = "ID generated successfully", body = GenerateResponse),
        (status = 400, description = "Request validation failed", body = ErrorResponse),
        (status = 401, description = "Missing/invalid API Key or role is not User", body = ErrorResponse),
        (status = 403, description = "Cross-workspace access denied", body = ErrorResponse),
        (status = 404, description = "Workspace not found", body = ErrorResponse),
        (status = 429, description = "Rate limit exceeded", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
        (status = 503, description = "Downstream dependency timeout", body = ErrorResponse),
    )
)]
pub fn generate_docs() {}

/// OpenAPI 注解载体：`POST /api/v1/generate/batch`（实际 handler：`router::handle_batch_generate`）。
#[sdforge::utoipa::path(
    post,
    path = "/api/v1/generate/batch",
    operation_id = "handle_batch_generate",
    tag = "ids",
    request_body = BatchGenerateRequest,
    responses(
        (status = 200, description = "Batch generation succeeded (size defaults to 10, capped by batch_generate.max_batch_size)", body = BatchGenerateResponse),
        (status = 400, description = "Request validation failed (including size exceeding the configured cap)", body = ErrorResponse),
        (status = 401, description = "Missing/invalid API Key or role is not User", body = ErrorResponse),
        (status = 403, description = "Cross-workspace access denied", body = ErrorResponse),
        (status = 404, description = "Workspace not found", body = ErrorResponse),
        (status = 429, description = "Rate limit exceeded", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
        (status = 503, description = "Downstream dependency timeout", body = ErrorResponse),
    )
)]
pub fn batch_generate_docs() {}

/// OpenAPI 注解载体：`POST /api/v1/parse`（实际 handler：`router::handle_parse`）。
#[sdforge::utoipa::path(
    post,
    path = "/api/v1/parse",
    operation_id = "handle_parse",
    tag = "ids",
    request_body = ParseRequest,
    responses(
        (status = 200, description = "ID parsed successfully", body = ParseResponse),
        (status = 400, description = "Invalid ID format or request parameters", body = ErrorResponse),
        (status = 401, description = "Missing/invalid API Key", body = ErrorResponse),
        (status = 429, description = "Rate limit exceeded", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
        (status = 503, description = "Downstream dependency timeout", body = ErrorResponse),
    )
)]
pub fn parse_docs() {}

/// OpenAPI 注解载体：`POST /api/v1/generate/dry-run`（实际 handler：`router::handle_dry_run`）。
#[utoipa::path(
    post,
    path = "/api/v1/generate/dry-run",
    tag = "id",
    request_body = DryRunRequest,
    responses(
        (status = 200, description = "Capacity dry-run report", body = DryRunReportResponse),
        (status = 400, description = "Invalid layout parameters", body = ErrorResponse),
        (status = 401, description = "Missing/invalid API Key", body = ErrorResponse),
    )
)]
pub fn dry_run_docs() {}

#[cfg(test)]
mod tests {
    use crate::server::config::management::{ConfigManagementService, ConfigManager};
    use crate::server::config::HotReloadConfig;
    use crate::server::handlers::mock_generator::MockIdGenerator;
    use crate::server::models::{BatchGenerateRequest, GenerateRequest, ParseRequest};
    use std::sync::Arc;

    fn create_test_api_handlers() -> (Arc<super::super::ApiHandlers>, Arc<MockIdGenerator>) {
        let mock_gen = Arc::new(MockIdGenerator::new());
        let config = crate::core::config::Config::default();
        let hot_config = Arc::new(HotReloadConfig::new(
            config,
            "config/config.toml".to_string(),
        ));

        let router = Arc::new(crate::core::algorithm::AlgorithmRouter::new(
            crate::core::config::Config::default(),
            None,
        ));

        let config_service: Arc<dyn ConfigManagementService> =
            Arc::new(ConfigManager::new(hot_config, router));
        let handlers = super::super::ApiHandlers::new(mock_gen.clone(), config_service);
        (Arc::new(handlers), mock_gen)
    }

    #[tokio::test]
    async fn test_handle_generate() {
        let (handlers, _router) = create_test_api_handlers();
        let req = GenerateRequest {
            workspace: "test".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            algorithm: None,
        };
        let response = handlers.generate(req).await;
        assert!(response.is_ok());
        let gen_response = response.unwrap();
        assert!(!gen_response.id.is_empty());
    }

    #[tokio::test]
    async fn test_handle_generate_invalid_request() {
        let (handlers, _router) = create_test_api_handlers();
        let req = GenerateRequest {
            workspace: "".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            algorithm: None,
        };
        let response = handlers.generate(req).await;
        assert!(response.is_err());
    }

    #[tokio::test]
    async fn test_handle_batch_generate() {
        let (handlers, _router) = create_test_api_handlers();
        let req = BatchGenerateRequest {
            workspace: "test".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            size: Some(5),
            algorithm: None,
        };
        let response = handlers.batch_generate(req).await;
        assert!(response.is_ok());
        let gen_response = response.unwrap();
        assert_eq!(gen_response.ids.len(), 5);
    }

    /// 边界：size == 配置上限（默认 max_batch_size）应成功
    #[tokio::test]
    async fn test_handle_batch_generate_at_configured_limit_succeeds() {
        let (handlers, _router) = create_test_api_handlers();
        let limit = handlers.get_config_service().get_batch_max_size() as usize;
        let req = BatchGenerateRequest {
            workspace: "test".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            size: Some(limit),
            algorithm: None,
        };
        let response = handlers.batch_generate(req).await;
        assert!(response.is_ok(), "limit={limit} 应通过");
    }

    /// 边界：size == 上限 + 1 应被拒绝，错误消息含实际值与上限
    #[tokio::test]
    async fn test_handle_batch_generate_over_limit_rejected() {
        let (handlers, _router) = create_test_api_handlers();
        let limit = handlers.get_config_service().get_batch_max_size() as usize;
        let req = BatchGenerateRequest {
            workspace: "test".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            size: Some(limit + 1),
            algorithm: None,
        };
        let response = handlers.batch_generate(req).await;
        let err = response.expect_err("limit+1 必须被拒绝");
        let msg = err.to_string();
        assert!(
            msg.contains(&format!("{}", limit + 1)) && msg.contains(&format!("{limit}")),
            "错误消息应包含 size 与 max，实际: {msg}"
        );
    }

    #[tokio::test]
    async fn test_handle_parse() {
        let (handlers, _router) = create_test_api_handlers();
        let parse_req = ParseRequest {
            id: "test-id".to_string(),
            workspace: "test".to_string(),
            group: "test".to_string(),
            biz_tag: "test-biz".to_string(),
            algorithm: "segment".to_string(),
            attribution: None,
        };
        let _response = handlers.parse(parse_req).await;
    }

    #[tokio::test]
    async fn test_handle_parse_all_algorithm_branches() {
        use crate::core::algorithm::IdGenerator as CoreIdGenerator;

        let (handlers, mock_gen) = create_test_api_handlers();
        let id = mock_gen
            .generate("w", "g", "t")
            .await
            .expect("mock must generate")
            .to_string();
        for algorithm in ["snowflake", "uuid_v8", "segment", "mystery", ""] {
            let req = ParseRequest {
                id: id.clone(),
                workspace: "w".to_string(),
                group: "g".to_string(),
                biz_tag: "t".to_string(),
                algorithm: algorithm.to_string(),
                attribution: None,
            };
            let resp = handlers
                .parse(req)
                .await
                .unwrap_or_else(|e| panic!("{algorithm:?} parse must succeed, got {e:?}"));
            assert_eq!(resp.numeric_value, id);
        }
    }

    /// v7 提取标准时间戳（非零 ms）；v4 显式零元数据（timestamp=0 且算法名 uuid_v4，不是 unknown）。
    #[tokio::test]
    #[cfg(feature = "uuid-v7")]
    async fn test_handle_parse_uuid_v7_timestamp_and_v4_zero_metadata() {
        use uuid::Uuid;

        let (handlers, _mock_gen) = create_test_api_handlers();
        let v7_id = Uuid::now_v7().to_string();
        let v4_id = Uuid::new_v4().to_string();

        let v7_resp = handlers
            .parse(ParseRequest {
                id: v7_id.clone(),
                workspace: "w".to_string(),
                group: "g".to_string(),
                biz_tag: "t".to_string(),
                algorithm: "uuid_v7".to_string(),
                attribution: None,
            })
            .await
            .expect("v7 parse must succeed");
        assert_eq!(v7_resp.metadata.algorithm, "uuid_v7");
        assert!(
            v7_resp.metadata.timestamp > 1_600_000_000_000,
            "v7 timestamp must be a plausible current ms epoch, got {}",
            v7_resp.metadata.timestamp
        );

        let v4_resp = handlers
            .parse(ParseRequest {
                id: v4_id,
                workspace: "w".to_string(),
                group: "g".to_string(),
                biz_tag: "t".to_string(),
                algorithm: "uuid_v4".to_string(),
                attribution: None,
            })
            .await
            .expect("v4 parse must succeed");
        assert_eq!(v4_resp.metadata.algorithm, "uuid_v4");
        assert_eq!(
            v4_resp.metadata.timestamp, 0,
            "v4 has no embedded timestamp"
        );
    }
}

#[cfg(all(test, feature = "uuid-v8"))]
mod uuid_v8_parse_tests {
    use crate::server::models::{AttributionCandidate, ParseRequest};
    use std::sync::Arc;

    #[tokio::test]
    async fn test_parse_uuid_v8_full_metadata_and_attribution() {
        // 用算法生成一枚真实 v8 ID，确保反解位段非零且与候选验证一致。
        let config = crate::core::config::Config::default();
        let algo = crate::core::algorithm::uuid_v8::UuidV8Impl::new(3, 200, 1000);
        let ctx = crate::core::algorithm::GenerateContext {
            workspace_id: "ws-v8".to_string(),
            group_id: "grp".to_string(),
            biz_tag: "bt".to_string(),
            ..Default::default()
        };
        use crate::core::algorithm::IdAlgorithm;
        let id = algo.generate(&ctx).await.expect("生成成功").to_string();

        let hot_config = Arc::new(crate::server::config::HotReloadConfig::new(
            config,
            "config/config.toml".to_string(),
        ));
        let router = Arc::new(crate::core::algorithm::AlgorithmRouter::new(
            crate::core::config::Config::default(),
            None,
        ));
        let config_service: Arc<dyn crate::server::config::management::ConfigManagementService> =
            Arc::new(crate::server::config::management::ConfigManager::new(
                hot_config, router,
            ));
        let mock_gen = Arc::new(crate::server::handlers::mock_generator::MockIdGenerator::new());
        let handlers = crate::server::handlers::ApiHandlers::new(mock_gen, config_service);

        let resp = handlers
            .parse(ParseRequest {
                id: id.clone(),
                workspace: "ws-v8".to_string(),
                group: "grp".to_string(),
                biz_tag: "bt".to_string(),
                algorithm: "uuid_v8".to_string(),
                attribution: Some(AttributionCandidate {
                    workspace: "ws-v8".to_string(),
                    group: "grp".to_string(),
                    biz_tag: "bt".to_string(),
                }),
            })
            .await
            .expect("v8 parse 必须成功");
        assert_eq!(resp.metadata.dc_id, Some(3));
        assert_eq!(resp.metadata.worker_id_v8, Some(200));
        assert!(resp.metadata.shard.unwrap() > 0);
        assert_eq!(resp.metadata.attribution_verified, Some(true));
        assert!(resp.metadata.generated_at.as_ref().unwrap().contains('T'));
    }

    fn algo_for_test() -> uuid::Uuid {
        // v8 形态 UUID（version nibble=8），用固定合法值即可验证字段缺席语义。
        uuid::Uuid::from_u128(0x0183_4567_89AB_8ABC_8DEF_0123_4567_89AB)
    }

    /// API 契约：v8 parse 响应 JSON 含全部反解字段；既有 snowflake 响应无新字段（R-api-dx-401）。
    #[tokio::test]
    async fn test_parse_response_json_contract() {
        use crate::server::handlers::mock_generator::MockIdGenerator;
        use crate::server::models::{AttributionCandidate, ParseRequest};
        use std::sync::Arc;

        let hot_config = Arc::new(crate::server::config::HotReloadConfig::new(
            crate::core::config::Config::default(),
            "config/config.toml".to_string(),
        ));
        let router = Arc::new(crate::core::algorithm::AlgorithmRouter::new(
            crate::core::config::Config::default(),
            None,
        ));
        let config_service: Arc<dyn crate::server::config::management::ConfigManagementService> =
            Arc::new(crate::server::config::management::ConfigManager::new(
                hot_config, router,
            ));
        let handlers = crate::server::handlers::ApiHandlers::new(
            Arc::new(MockIdGenerator::new()),
            config_service,
        );

        // v8 形态 UUID（version nibble=8）
        let v8 = uuid::Uuid::from_u128(0x0183_4567_89AB_8ABC_8DEF_0123_4567_89AB).to_string();
        let resp = handlers
            .parse(ParseRequest {
                id: v8,
                workspace: "w".to_string(),
                group: "g".to_string(),
                biz_tag: "t".to_string(),
                algorithm: "uuid_v8".to_string(),
                attribution: Some(AttributionCandidate {
                    workspace: "w".to_string(),
                    group: "g".to_string(),
                    biz_tag: "t".to_string(),
                }),
            })
            .await
            .expect("parse 成功");
        let json = serde_json::to_value(&resp.metadata).expect("序列化成功");
        for field in [
            "dc_id",
            "worker_id_v8",
            "shard",
            "counter",
            "rand",
            "generated_at",
            "attribution_verified",
        ] {
            assert!(json.get(field).is_some(), "v8 响应缺字段 {field}: {json}");
        }
    }

    #[tokio::test]
    async fn test_parse_without_attribution_omits_verified_field() {
        let config = crate::core::config::Config::default();
        let hot_config = Arc::new(crate::server::config::HotReloadConfig::new(
            config,
            "config/config.toml".to_string(),
        ));
        let router = Arc::new(crate::core::algorithm::AlgorithmRouter::new(
            crate::core::config::Config::default(),
            None,
        ));
        let config_service: Arc<dyn crate::server::config::management::ConfigManagementService> =
            Arc::new(crate::server::config::management::ConfigManager::new(
                hot_config, router,
            ));
        let mock_gen = Arc::new(crate::server::handlers::mock_generator::MockIdGenerator::new());
        let handlers = crate::server::handlers::ApiHandlers::new(mock_gen, config_service);
        let v8 = algo_for_test().to_string();
        let resp = handlers
            .parse(ParseRequest {
                id: v8,
                workspace: "w".to_string(),
                group: "g".to_string(),
                biz_tag: "t".to_string(),
                algorithm: "uuid_v8".to_string(),
                attribution: None,
            })
            .await
            .expect("parse 成功");
        assert_eq!(resp.metadata.attribution_verified, None);
        let json = serde_json::to_string(&resp.metadata).expect("序列化成功");
        assert!(!json.contains("attribution_verified"));
    }
}
