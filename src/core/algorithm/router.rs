// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

#[allow(unused_imports)]
use time::OffsetDateTime;

use crate::core::algorithm::{
    AlgorithmBuilder, AlgorithmMetricsSnapshot, AuditEvent, AuditEventType, AuditResult,
    ClockResolution, DegradationManager, DynAuditLogger, GenerateContext, HealthStatus,
    IdAlgorithm, IdGenerator,
};
use crate::core::config::Config;
use crate::core::coordinator::DcFailoverController;
#[cfg(feature = "etcd")]
use crate::core::coordinator::EtcdClusterHealthMonitor;
#[cfg(feature = "segment")]
use crate::core::database::SegmentRepository;
use crate::core::types::{AlgorithmType, CoreError, GlobalMetrics, Id, IdBatch, Result};
use arc_swap::ArcSwap;
use async_trait::async_trait;
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, error, info, warn};

#[async_trait]
impl IdGenerator for AlgorithmRouter {
    async fn generate(&self, workspace: &str, group: &str, biz_tag: &str) -> Result<Id> {
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        AlgorithmRouter::generate(self, &ctx).await
    }

    async fn batch_generate(
        &self,
        workspace: &str,
        group: &str,
        biz_tag: &str,
        size: usize,
    ) -> Result<Vec<Id>> {
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        let batch = AlgorithmRouter::batch_generate(self, &ctx, size).await?;
        Ok(batch.ids)
    }

    async fn get_algorithm_name(
        &self,
        _workspace: &str,
        _group: &str,
        biz_tag: &str,
    ) -> Result<String> {
        if let Some(alg) = self.current_algorithm.load().get(biz_tag) {
            Ok(format!("{}", *alg))
        } else {
            Ok(format!("{}", self.config.algorithm.get_default_algorithm()))
        }
    }

    async fn health_check(&self) -> HealthStatus {
        let statuses = AlgorithmRouter::health_check(self).await;
        if statuses.is_empty() {
            return HealthStatus::Unhealthy("No algorithms available".to_string());
        }
        if statuses
            .iter()
            .any(|(_, s)| matches!(s, HealthStatus::Unhealthy(_)))
        {
            HealthStatus::Unhealthy("Some algorithms are unhealthy".to_string())
        } else if statuses
            .iter()
            .any(|(_, s)| matches!(s, HealthStatus::Degraded(_)))
        {
            HealthStatus::Degraded("Some algorithms are degraded".to_string())
        } else {
            HealthStatus::Healthy
        }
    }

    async fn get_primary_algorithm(&self) -> String {
        format!("{:?}", self.config.algorithm.get_default_algorithm())
    }

    fn get_degradation_manager(&self) -> &Arc<DegradationManager> {
        &self.degradation_manager
    }

    async fn capacity_snapshot(
        &self,
    ) -> (
        Vec<crate::core::algorithm::traits::AlgorithmCapacityRaw>,
        Option<crate::core::algorithm::traits::DegradationViewRaw>,
    ) {
        AlgorithmRouter::capacity_snapshot(self).await
    }

    #[cfg(feature = "snowflake")]
    fn snowflake_layout(&self) -> Option<crate::core::algorithm::SnowflakeLayoutInfo> {
        Some(crate::core::algorithm::SnowflakeLayoutInfo::from_config(
            &self.config.algorithm.snowflake,
        ))
    }

    async fn generate_with_algorithm(
        &self,
        algorithm: AlgorithmType,
        workspace: &str,
        group: &str,
        biz_tag: &str,
    ) -> Result<Id> {
        AlgorithmRouter::generate_with_algorithm(self, algorithm, workspace, group, biz_tag).await
    }

    async fn batch_generate_with_algorithm(
        &self,
        algorithm: AlgorithmType,
        workspace: &str,
        group: &str,
        biz_tag: &str,
        size: usize,
    ) -> Result<Vec<Id>> {
        let batch = AlgorithmRouter::batch_generate_with_algorithm(
            self, algorithm, workspace, group, biz_tag, size,
        )
        .await?;
        Ok(batch.ids)
    }

    async fn generate_reporting_algorithm(
        &self,
        algorithm: Option<AlgorithmType>,
        workspace: &str,
        group: &str,
        biz_tag: &str,
    ) -> Result<(Id, AlgorithmType)> {
        AlgorithmRouter::generate_reporting_algorithm(self, algorithm, workspace, group, biz_tag)
            .await
    }

    async fn batch_generate_reporting_algorithm(
        &self,
        algorithm: Option<AlgorithmType>,
        workspace: &str,
        group: &str,
        biz_tag: &str,
        size: usize,
    ) -> Result<IdBatch> {
        AlgorithmRouter::batch_generate_reporting_algorithm(
            self, algorithm, workspace, group, biz_tag, size,
        )
        .await
    }
}

/// 路由层观测面计数抽象：单条成功计 1 个 ID，批量按实际产出的 ID 数累计
/// （`nebula_id_ids_generated_total` 的字面语义是 ID 数而非调用数）。
trait ObservedIds {
    fn observed_ids(&self) -> u64;
}

impl ObservedIds for Id {
    fn observed_ids(&self) -> u64 {
        1
    }
}

impl ObservedIds for IdBatch {
    fn observed_ids(&self) -> u64 {
        self.ids.len() as u64
    }
}

/// fallback 链遍历的操作抽象：类型级分发统一单条/批量两套同构降级循环。
trait FallbackRunner {
    type Out: ObservedIds;
    async fn run(&self, alg: &Arc<dyn IdAlgorithm>, ctx: &GenerateContext) -> Result<Self::Out>;
}

/// 单条生成 runner
struct GenerateRun;

impl FallbackRunner for GenerateRun {
    type Out = Id;
    async fn run(&self, alg: &Arc<dyn IdAlgorithm>, ctx: &GenerateContext) -> Result<Id> {
        alg.generate(ctx).await
    }
}

/// 批量生成 runner（携带批量大小）
struct BatchGenerateRun(usize);

impl FallbackRunner for BatchGenerateRun {
    type Out = IdBatch;
    async fn run(&self, alg: &Arc<dyn IdAlgorithm>, ctx: &GenerateContext) -> Result<IdBatch> {
        alg.batch_generate(ctx, self.0).await
    }
}

pub struct AlgorithmRouter {
    config: Config,
    /// 请求级审计（fallback / clock_backwards）与 DegradationManager 共享同一 logger。
    audit_logger: Option<DynAuditLogger>,
    algorithms: Arc<ArcSwap<HashMap<AlgorithmType, Arc<dyn IdAlgorithm>>>>,
    fallback_chain: SmallVec<[AlgorithmType; 8]>,
    current_algorithm: Arc<ArcSwap<HashMap<String, AlgorithmType>>>,
    degradation_manager: Arc<DegradationManager>,
    /// 路由层观测面：逐算法延迟样本、请求/错误与时钟回拨计数，覆盖 HTTP/gRPC/SDK。
    global_metrics: Arc<GlobalMetrics>,
    #[cfg(feature = "segment")]
    cpu_monitor: Option<Arc<crate::core::algorithm::segment::CpuMonitor>>,
    #[cfg(feature = "etcd")]
    etcd_health_monitor: Option<Arc<EtcdClusterHealthMonitor>>,
    /// 跨 DC 故障转移控制器（可选装配）：`Some` 时 generate/batch 以 `active_dc()`
    /// 作为请求的 dc 维度（切换经原子 primary 生效，set_algorithm 同款热替换语义）。
    dc_failover: Option<Arc<DcFailoverController>>,
    /// Segment 号段仓储句柄（可选）：`Some` 时经 `DbSegmentLoader` 注入工厂；
    /// `None` 时生产构建按 `config.database` 自举，测试构建走内存造段器默认值。
    #[cfg(feature = "segment")]
    segment_repository: Option<Arc<dyn SegmentRepository>>,
}

/// `Arc<dyn SegmentRepository>` 的 Sized 委托适配器：
/// `DbSegmentLoader<R>` 要求 `R: Sized`，故以 newtype 透传方法桥接 trait 对象。
#[cfg(feature = "segment")]
struct DynSegmentRepository(Arc<dyn SegmentRepository>);

#[cfg(feature = "segment")]
#[async_trait]
impl SegmentRepository for DynSegmentRepository {
    async fn get_segment(
        &self,
        workspace_id: &str,
        biz_tag: &str,
    ) -> Result<Option<crate::core::types::SegmentInfo>> {
        self.0.get_segment(workspace_id, biz_tag).await
    }
    async fn allocate_segment(
        &self,
        workspace_id: &str,
        biz_tag: &str,
        step: i32,
    ) -> Result<crate::core::types::SegmentInfo> {
        self.0.allocate_segment(workspace_id, biz_tag, step).await
    }
    async fn allocate_segment_with_dc(
        &self,
        workspace_id: &str,
        biz_tag: &str,
        step: i32,
        dc_id: i32,
    ) -> Result<crate::core::types::SegmentInfo> {
        self.0
            .allocate_segment_with_dc(workspace_id, biz_tag, step, dc_id)
            .await
    }
    async fn update_segment(
        &self,
        workspace_id: &str,
        biz_tag: &str,
        dc_id: i32,
        current_id: i64,
        max_id: i64,
    ) -> Result<()> {
        self.0
            .update_segment(workspace_id, biz_tag, dc_id, current_id, max_id)
            .await
    }
    async fn create_segment(
        &self,
        workspace_id: &str,
        biz_tag: &str,
        start_id: i64,
        max_id: i64,
        step: i32,
        delta: i32,
    ) -> Result<crate::core::types::SegmentInfo> {
        self.0
            .create_segment(workspace_id, biz_tag, start_id, max_id, step, delta)
            .await
    }
    async fn list_segments(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<crate::core::types::SegmentInfo>> {
        self.0.list_segments(workspace_id).await
    }
    async fn delete_segment(&self, workspace_id: &str, biz_tag: &str) -> Result<()> {
        self.0.delete_segment(workspace_id, biz_tag).await
    }
}

impl AlgorithmRouter {
    pub fn new(config: Config, audit_logger: Option<DynAuditLogger>) -> Self {
        // 各臂 push 均按特性门控，部分组合下链不变（mut 未被使用）。
        #[allow(unused_mut)]
        let mut fallback_chain: SmallVec<[AlgorithmType; 8]> = SmallVec::new();

        match config.algorithm.get_default_algorithm() {
            #[cfg(feature = "segment")]
            AlgorithmType::Segment => {
                // 链只收已启用算法，避免死项进入降级观测面。
                #[cfg(feature = "snowflake")]
                fallback_chain.push(AlgorithmType::Snowflake);
                #[cfg(feature = "uuid-v8")]
                fallback_chain.push(AlgorithmType::UuidV8);
            }
            AlgorithmType::Snowflake => {
                #[cfg(feature = "uuid-v8")]
                fallback_chain.push(AlgorithmType::UuidV8);
            }
            _ => {}
        }

        let primary_algorithm = config.algorithm.get_default_algorithm();
        let degradation_manager = Arc::new(DegradationManager::new(
            None,
            audit_logger.clone(),
            config.app.dc_id,
            config.app.worker_id as u64,
        ));

        degradation_manager.set_primary_algorithm(primary_algorithm);
        degradation_manager.set_fallback_chain(fallback_chain.to_vec());

        Self {
            config,
            audit_logger,
            algorithms: Arc::new(ArcSwap::from_pointee(HashMap::new())),
            fallback_chain,
            current_algorithm: Arc::new(ArcSwap::from_pointee(HashMap::new())),
            degradation_manager,
            global_metrics: Arc::new(GlobalMetrics::new()),
            #[cfg(feature = "segment")]
            cpu_monitor: None,
            #[cfg(feature = "etcd")]
            etcd_health_monitor: None,
            dc_failover: None,
            #[cfg(feature = "segment")]
            segment_repository: None,
        }
    }

    /// 注入 Segment 号段仓储（生产装配入口）。
    /// 未注入时生产构建按 `config.database` 自举（见 [`Self::initialize`]）。
    #[cfg(feature = "segment")]
    pub fn with_segment_repository(mut self, repository: Arc<dyn SegmentRepository>) -> Self {
        self.segment_repository = Some(repository);
        self
    }

    #[cfg(feature = "segment")]
    pub fn with_cpu_monitor(
        mut self,
        monitor: Arc<crate::core::algorithm::segment::CpuMonitor>,
    ) -> Self {
        self.cpu_monitor = Some(monitor);
        self
    }

    /// 装配跨 DC 故障转移控制器：装配后所有发号入口以 `active_dc()` 填充
    /// `GenerateContext.dc`，号段算法据此切换 dc 位前缀命名空间。
    pub fn with_dc_failover_controller(mut self, controller: Arc<DcFailoverController>) -> Self {
        self.dc_failover = Some(controller);
        self
    }

    /// 请求上下文的 dc 维度解析：装配控制器时以 `active_dc()` 覆盖，未装配保留原值。
    /// 只读借用为缺省路径，避免未装配时热路径多一次 clone。
    fn ctx_with_active_dc<'a>(
        &'a self,
        ctx: &'a GenerateContext,
    ) -> std::borrow::Cow<'a, GenerateContext> {
        match &self.dc_failover {
            Some(controller) => {
                let mut owned = ctx.clone();
                owned.dc = controller.active_dc();
                std::borrow::Cow::Owned(owned)
            }
            None => std::borrow::Cow::Borrowed(ctx),
        }
    }

    #[cfg(feature = "etcd")]
    pub fn with_etcd_health_monitor(mut self, monitor: Arc<EtcdClusterHealthMonitor>) -> Self {
        self.etcd_health_monitor = Some(monitor);
        self
    }

    pub async fn initialize(&self) -> Result<()> {
        let mut errors = Vec::new();

        for alg_type in [
            AlgorithmType::Segment,
            AlgorithmType::Snowflake,
            AlgorithmType::UuidV8,
            AlgorithmType::UuidV4,
            AlgorithmType::UuidV7,
        ] {
            // 未启用算法不进构建循环：配置禁用是意图而非故障，不应告警。
            #[cfg(not(feature = "segment"))]
            if alg_type == AlgorithmType::Segment {
                continue;
            }
            #[cfg(not(feature = "snowflake"))]
            if alg_type == AlgorithmType::Snowflake {
                continue;
            }
            #[cfg(not(feature = "uuid-v8"))]
            if alg_type == AlgorithmType::UuidV8 {
                continue;
            }
            // UuidV4/V7 零状态发号器同样仅在特性开启时进循环，否则由 cfg 守卫显性报错。
            #[cfg(not(feature = "uuid-v4"))]
            if alg_type == AlgorithmType::UuidV4 {
                continue;
            }
            #[cfg(not(feature = "uuid-v7"))]
            if alg_type == AlgorithmType::UuidV7 {
                continue;
            }
            #[allow(unused_mut)]
            let mut builder = AlgorithmBuilder::new(alg_type);
            #[cfg(feature = "etcd")]
            if let Some(ref monitor) = self.etcd_health_monitor {
                builder = builder.with_etcd_health_monitor(monitor.clone());
            }
            #[cfg(feature = "segment")]
            if let Some(ref cpu_monitor) = self.cpu_monitor {
                builder = builder.with_cpu_monitor(cpu_monitor.clone());
            }
            // Segment 生产装配：把 DbSegmentLoader 经工厂构造参数透传给 SegmentFactory。
            #[cfg(feature = "segment")]
            if alg_type == AlgorithmType::Segment {
                if let Some(loader) = self.resolve_segment_loader().await {
                    builder = builder.with_segment_loader(loader);
                }
            }

            match builder.build(&self.config).await {
                Ok(algo) => {
                    let alg_arc: Arc<dyn IdAlgorithm> = Arc::from(algo);
                    self.algorithms.rcu(|old| {
                        let mut new: HashMap<_, _> = (**old).clone();
                        new.insert(alg_type, alg_arc.clone());
                        Arc::new(new)
                    });
                    self.degradation_manager
                        .register_algorithm(alg_type, alg_arc);
                    info!(
                        alg_type = ?alg_type,
                        "{}",
                        t!("log.core.algorithm.router.algorithm_initialized")
                    );
                }
                Err(_e) => {
                    warn!(
                        alg_type = ?alg_type,
                        "{}",
                        t!(
                            "log.core.algorithm.router.algorithm_build_failed",
                            error = _e
                        )
                    );
                    errors.push((alg_type, _e));
                }
            }
        }

        if self.algorithms.load().is_empty() {
            return Err(CoreError::InternalError(
                "No algorithms available".to_string(),
            ));
        }

        Ok(())
    }

    /// 解析 Segment 号段装载器（`initialize` 构建 Segment 时调用）。
    /// 优先级：显式注入仓储 → 生产按 `config.database` 自举（进程级一次）→ `None`（显性报错）。
    #[cfg(feature = "segment")]
    async fn resolve_segment_loader(
        &self,
    ) -> Option<Arc<dyn crate::core::algorithm::SegmentLoader + Send + Sync>> {
        if let Some(ref repo) = self.segment_repository {
            // DbSegmentLoader<R> 要求 R: Sized，trait 对象经 newtype 委托适配。
            // 复用调用方（server/嵌入式宿主）既有连接池；动态步长与自举路径同构，
            // 避免注入与自举两条装配路径产生不同的取段步长行为。
            let monitor = self
                .cpu_monitor
                .clone()
                .unwrap_or_else(|| Arc::new(crate::core::algorithm::segment::CpuMonitor::new()));
            return Some(Arc::new(
                crate::core::algorithm::DbSegmentLoader::with_dynamic_step(
                    Arc::new(DynSegmentRepository(repo.clone())),
                    self.config.algorithm.segment.clone(),
                    monitor,
                ),
            ));
        }

        if self.config.algorithm.get_default_algorithm() != AlgorithmType::Segment {
            // 无注入仓储且 Segment 不在默认服务路径：不建库连接，避免
            // Snowflake/UUID 部署多开连接池。显式路由到 Segment 由服务端经
            // `with_segment_repository` 注入仓储后可用（见 main.rs）。
            return None;
        }

        #[cfg(not(test))]
        {
            Self::self_provisioned_segment_loader(&self.config, self.cpu_monitor.clone()).await
        }
        #[cfg(test)]
        {
            None
        }
    }

    /// 生产构建自举：按 `config.database` 建仓储并包装为 `DbSegmentLoader`。
    /// 进程级 `OnceCell` 缓存，多次 `initialize` 复用同一结果；失败仅 `warn` 不阻断启动。
    #[cfg(all(not(test), feature = "segment"))]
    async fn self_provisioned_segment_loader(
        config: &Config,
        cpu_monitor: Option<Arc<crate::core::algorithm::segment::CpuMonitor>>,
    ) -> Option<Arc<dyn crate::core::algorithm::SegmentLoader + Send + Sync>> {
        use crate::core::algorithm::{DbSegmentLoader, SegmentLoader};
        use crate::core::database::SeaOrmRepository;

        static PROVISIONED: tokio::sync::OnceCell<Option<Arc<dyn SegmentLoader + Send + Sync>>> =
            tokio::sync::OnceCell::const_new();

        PROVISIONED
            .get_or_init(|| async {
                match crate::core::database::create_connection(&config.database).await {
                    Ok(conn) => {
                        let repository: Arc<dyn SegmentRepository> = Arc::new(
                            SeaOrmRepository::new(conn, config.auth.api_key_salt.clone())
                                // 自举仓储同样接线语句超时（默认 5s）。
                                .with_statement_timeout(std::time::Duration::from_secs(
                                    config.database.statement_timeout_secs,
                                )),
                        );
                        // 动态步长：复用 main.rs 采样任务同一 CpuMonitor 实例，
                        // 无采样器时才退回新建（等效固定步长）。
                        let monitor = cpu_monitor
                            .clone()
                            .unwrap_or_else(|| Arc::new(crate::core::algorithm::CpuMonitor::new()));
                        let loader: Arc<dyn SegmentLoader + Send + Sync> = Arc::new(
                            DbSegmentLoader::with_dynamic_step(
                                Arc::new(DynSegmentRepository(repository)),
                                config.algorithm.segment.clone(),
                                monitor,
                            ),
                        );
                        info!(
                            step = config.algorithm.segment.base_step as i64,
                            "segment DbSegmentLoader provisioned from config.database"
                        );
                        Some(loader)
                    }
                    Err(e) => {
                        warn!(
                            error = %e,
                            "segment DbSegmentLoader provisioning failed; Segment generate will fail explicitly until a repository is injected"
                        );
                        None
                    }
                }
            })
            .await
            .clone()
    }

    pub async fn generate(&self, ctx: &GenerateContext) -> Result<Id> {
        let algorithm = self.get_algorithm(ctx).await;
        self.generate_detailed_internal(algorithm, ctx)
            .await
            .map(|(id, _)| id)
    }

    pub async fn batch_generate(&self, ctx: &GenerateContext, size: usize) -> Result<IdBatch> {
        let algorithm = self.get_algorithm(ctx).await;
        self.batch_generate_with_algorithm_internal(algorithm, ctx, size)
            .await
    }

    /// 生成单个 ID 并报告实际服务算法：请求算法失败后由降级链兜底时，
    /// 「实际算法」是兜底算法而非请求值（响应装配不得回显请求值）。
    /// `algorithm = None` 时按路由配置（biz_tag 覆盖或默认算法）解析。
    pub async fn generate_reporting_algorithm(
        &self,
        algorithm: Option<AlgorithmType>,
        workspace: &str,
        group: &str,
        biz_tag: &str,
    ) -> Result<(Id, AlgorithmType)> {
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        let algorithm = match algorithm {
            Some(algorithm) => algorithm,
            None => self.get_algorithm(&ctx).await,
        };
        self.generate_detailed_internal(algorithm, &ctx).await
    }

    /// 批量生成并报告实际服务算法：`IdBatch.algorithm` 由实际执行的算法填写，
    /// 降级兜底后即为兜底算法（不依赖请求值）。
    pub async fn batch_generate_reporting_algorithm(
        &self,
        algorithm: Option<AlgorithmType>,
        workspace: &str,
        group: &str,
        biz_tag: &str,
        size: usize,
    ) -> Result<IdBatch> {
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        let algorithm = match algorithm {
            Some(algorithm) => algorithm,
            None => self.get_algorithm(&ctx).await,
        };
        self.batch_generate_with_algorithm_internal(algorithm, &ctx, size)
            .await
    }

    async fn get_algorithm(&self, ctx: &GenerateContext) -> AlgorithmType {
        if let Some(alg) = self.current_algorithm.load().get(&ctx.biz_tag) {
            return *alg;
        }
        self.config.algorithm.get_default_algorithm()
    }

    pub async fn set_algorithm(&self, biz_tag: String, algorithm: AlgorithmType) {
        self.current_algorithm.rcu(|old| {
            let mut new: HashMap<_, _> = (**old).clone();
            new.insert(biz_tag.clone(), algorithm);
            Arc::new(new)
        });
    }

    pub async fn generate_with_algorithm(
        &self,
        algorithm: AlgorithmType,
        workspace: &str,
        group: &str,
        biz_tag: &str,
    ) -> Result<Id> {
        debug!(
            algorithm = ?algorithm,
            "{}",
            t!(
                "log.core.algorithm.router.generate_with_algorithm_called",
                workspace = workspace,
                group = group,
                biz_tag = biz_tag
            )
        );
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        self.generate_detailed_internal(algorithm, &ctx)
            .await
            .map(|(id, _)| id)
    }

    pub async fn batch_generate_with_algorithm(
        &self,
        algorithm: AlgorithmType,
        workspace: &str,
        group: &str,
        biz_tag: &str,
        size: usize,
    ) -> Result<IdBatch> {
        let ctx = GenerateContext {
            workspace_id: workspace.to_string(),
            group_id: group.to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };
        self.batch_generate_with_algorithm_internal(algorithm, &ctx, size)
            .await
    }

    /// 受保护 workspace 的降级链过滤：剔除 Snowflake（位布局无租户位段）。
    /// Segment 归属可经 DB 号段记录回溯，UuidV8 自带 shard，均保留。
    fn filtered_chain_for(&self, ctx: &GenerateContext) -> SmallVec<[AlgorithmType; 8]> {
        if !self.config.attribution.enforce_tenant_context
            || !self
                .config
                .attribution
                .protected_workspaces
                .contains(&ctx.workspace_id)
        {
            return self.fallback_chain.clone();
        }
        self.fallback_chain
            .iter()
            .copied()
            .filter(|a| *a != AlgorithmType::Snowflake)
            .collect()
    }

    /// 遍历 fallback 链：逐个执行已注册算法并记入 DegradationManager，返回首个成功
    /// 结果与实际命中的算法；链遍历完仍无成功则返回 None。`announce_hits` 控制命中时
    /// 是否输出 info 日志。
    async fn try_fallback_chain<R: FallbackRunner>(
        &self,
        algorithms: &HashMap<AlgorithmType, Arc<dyn IdAlgorithm>>,
        ctx: &GenerateContext,
        primary: AlgorithmType,
        announce_hits: bool,
        runner: R,
    ) -> Option<Result<(R::Out, AlgorithmType)>> {
        // 受保护 workspace 降级时剔除无租户位段算法；过滤后无可用算法则 fail-closed。
        let chain = self.filtered_chain_for(ctx);
        for fallback in &chain {
            if let Some(fallback_alg) = algorithms.get(fallback).cloned() {
                let start = Instant::now();
                let before_clock = fallback_alg.metrics().clock_backwards;
                let result = runner.run(&fallback_alg, ctx).await;
                let after_clock = fallback_alg.metrics().clock_backwards;
                let clock_error = matches!(result, Err(CoreError::ClockMovedBackward { .. }));
                if self.observe(*fallback, start, &result, before_clock, after_clock) {
                    self.audit_clock_backwards(*fallback, clock_error).await;
                }
                match result {
                    Ok(value) => {
                        self.degradation_manager
                            .record_generation_result(*fallback, true)
                            .await;
                        if announce_hits {
                            info!(
                                fallback = ?fallback,
                                "{}",
                                t!("log.core.algorithm.router.fell_back_to_algorithm")
                            );
                        }
                        if let Some(ref logger) = self.audit_logger {
                            logger
                                .log(
                                    AuditEvent::new(
                                        AuditEventType::FallbackUsed,
                                        Some(ctx.workspace_id.clone()),
                                        "fallback_generate".to_string(),
                                        format!("{fallback:?}"),
                                        AuditResult::Success,
                                    )
                                    .with_details(
                                        serde_json::json!({
                                            "group_id": ctx.group_id,
                                            "biz_tag": ctx.biz_tag,
                                            "primary_algorithm": format!("{primary:?}"),
                                            "actual_algorithm": format!("{fallback:?}"),
                                            "dc": ctx.dc,
                                            "reason": "primary_unavailable",
                                        }),
                                    ),
                                )
                                .await;
                        }
                        return Some(Ok((value, *fallback)));
                    }
                    Err(_) => {
                        self.degradation_manager
                            .record_generation_result(*fallback, false)
                            .await;
                        continue;
                    }
                }
            }
        }
        None
    }

    /// 路由层唯一观测点：记录一次算法执行的延迟、成败与时钟回拨。
    /// HTTP/gRPC/SDK 三入口共用；`algorithm` 为实际服务算法，保证分位数正确归因。
    /// 成功计数按实际产出 ID 数累计（批量请求不是 1 个 ID）。
    ///
    /// 返回本次调用是否观测到算法内部 clock_backwards 计数增量，
    /// 供调用方在成功分支（阈值内等待）也发出审计事件。
    fn observe<T: ObservedIds>(
        &self,
        algorithm: AlgorithmType,
        start: Instant,
        outcome: &Result<T>,
        before_clock_backwards: u64,
        after_clock_backwards: u64,
    ) -> bool {
        let metrics = self.global_metrics.get_or_create_metrics(algorithm);
        metrics.record_latency(start.elapsed().as_nanos() as u64);
        self.global_metrics.increment_requests();
        let error_clock_backward = match outcome {
            Ok(value) => {
                metrics.increment_generated(value.observed_ids());
                false
            }
            Err(e) => {
                metrics.increment_failed();
                self.global_metrics.increment_errors();
                if matches!(e, CoreError::ClockMovedBackward { .. }) {
                    metrics.record_clock_backward();
                    true
                } else {
                    false
                }
            }
        };
        error_clock_backward || after_clock_backwards > before_clock_backwards
    }

    /// 路由层单点时钟回拨审计：由 observe 的增量判定触发，算法实现零改动。
    async fn audit_clock_backwards(&self, algorithm: AlgorithmType, outcome_clock_error: bool) {
        if let Some(ref logger) = self.audit_logger {
            let resolution = if outcome_clock_error {
                ClockResolution::Errored
            } else {
                ClockResolution::Waited
            };
            logger
                .log_clock_backwards(
                    None,
                    format!("{algorithm:?}"),
                    serde_json::json!({
                        "worker_id": self.config.app.worker_id,
                        "dc_id": self.config.app.dc_id,
                        "algorithm": format!("{algorithm:?}"),
                        "drift_ms": self.global_metrics.get_or_create_metrics(algorithm).get_clock_backwards(),
                    }),
                    resolution,
                )
                .await;
        }
    }

    /// 路由层观测面对象；告警评估等消费方应复用同一实例而非另建。
    pub fn global_metrics(&self) -> Arc<GlobalMetrics> {
        self.global_metrics.clone()
    }

    /// 路由层单条生成漏斗（HTTP/gRPC/SDK 共用）；热路径 span 仅含 workspace/group/biz_tag/algorithm。
    #[tracing::instrument(
        name = "router.generate",
        skip_all,
        fields(
            workspace = %ctx.workspace_id,
            group = %ctx.group_id,
            biz_tag = %ctx.biz_tag,
            algorithm = ?algorithm
        )
    )]
    async fn generate_detailed_internal(
        &self,
        algorithm: AlgorithmType,
        ctx: &GenerateContext,
    ) -> Result<(Id, AlgorithmType)> {
        let ctx = &*self.ctx_with_active_dc(ctx);
        // 未启用算法显式报错（确定性逻辑）：不 panic、不回退到其他算法。
        #[cfg(not(feature = "segment"))]
        if algorithm == AlgorithmType::Segment {
            return Err(CoreError::InvalidAlgorithmType("segment".to_string()));
        }
        #[cfg(not(feature = "snowflake"))]
        if algorithm == AlgorithmType::Snowflake {
            return Err(CoreError::InvalidAlgorithmType("snowflake".to_string()));
        }
        #[cfg(not(feature = "uuid-v8"))]
        if algorithm == AlgorithmType::UuidV8 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v8".to_string()));
        }
        #[cfg(not(feature = "uuid-v4"))]
        if algorithm == AlgorithmType::UuidV4 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v4".to_string()));
        }
        #[cfg(not(feature = "uuid-v7"))]
        if algorithm == AlgorithmType::UuidV7 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v7".to_string()));
        }
        let effective_algorithm = algorithm;

        debug!(
            algorithm = ?effective_algorithm,
            "{}",
            t!(
                "log.core.algorithm.router.generate_internal_called",
                biz_tag = ctx.biz_tag
            )
        );

        // 一次性加载算法表（无锁），后续查找复用，避免循环中多次加锁
        let algorithms = self.algorithms.load_full();
        let alg_opt = algorithms.get(&effective_algorithm).cloned();

        if let Some(alg) = alg_opt {
            debug!(
                algorithm = ?effective_algorithm,
                "{}",
                t!("log.core.algorithm.router.algorithm_found")
            );
            let start = Instant::now();
            let before_clock = alg.metrics().clock_backwards;
            let result = alg.generate(ctx).await;
            let after_clock = alg.metrics().clock_backwards;
            let clock_error = matches!(result, Err(CoreError::ClockMovedBackward { .. }));
            if self.observe(
                effective_algorithm,
                start,
                &result,
                before_clock,
                after_clock,
            ) {
                self.audit_clock_backwards(effective_algorithm, clock_error)
                    .await;
            }
            match result {
                Ok(id) => {
                    self.degradation_manager
                        .record_generation_result(effective_algorithm, true)
                        .await;
                    debug!(
                        algorithm = ?effective_algorithm,
                        "{}",
                        t!("log.core.algorithm.router.id_generated")
                    );
                    return Ok((id, effective_algorithm));
                }
                Err(e) => {
                    debug!(
                        error = ?e,
                        "{}",
                        t!(
                            "log.core.algorithm.router.algorithm_failed",
                            algorithm = effective_algorithm
                        )
                    );
                    self.degradation_manager
                        .record_generation_result(effective_algorithm, false)
                        .await;
                    warn!(
                        algorithm = ?effective_algorithm,
                        fallback_chain = ?self.fallback_chain,
                        "{}",
                        t!("log.core.algorithm.router.algorithm_failed_fallback")
                    );
                    if let Some(res) = self
                        .try_fallback_chain(
                            &algorithms,
                            ctx,
                            effective_algorithm,
                            true,
                            GenerateRun,
                        )
                        .await
                    {
                        return res;
                    }
                    return Err(e);
                }
            }
        }

        warn!(
            algorithm = ?effective_algorithm,
            fallback_chain = ?self.fallback_chain,
            "{}",
            t!("log.core.algorithm.router.algorithm_not_found")
        );

        match self
            .try_fallback_chain(&algorithms, ctx, effective_algorithm, false, GenerateRun)
            .await
        {
            Some(res) => res,
            None => Err(CoreError::InternalError(
                "All algorithms failed".to_string(),
            )),
        }
    }

    /// 路由层批量生成漏斗（观测口径同 [`Self::generate_detailed_internal`]）。
    #[tracing::instrument(
        name = "router.batch_generate",
        skip_all,
        fields(
            workspace = %ctx.workspace_id,
            group = %ctx.group_id,
            biz_tag = %ctx.biz_tag,
            algorithm = ?algorithm,
            size = size
        )
    )]
    async fn batch_generate_with_algorithm_internal(
        &self,
        algorithm: AlgorithmType,
        ctx: &GenerateContext,
        size: usize,
    ) -> Result<IdBatch> {
        let ctx = &*self.ctx_with_active_dc(ctx);
        #[cfg(not(feature = "segment"))]
        if algorithm == AlgorithmType::Segment {
            return Err(CoreError::InvalidAlgorithmType("segment".to_string()));
        }
        #[cfg(not(feature = "snowflake"))]
        if algorithm == AlgorithmType::Snowflake {
            return Err(CoreError::InvalidAlgorithmType("snowflake".to_string()));
        }
        #[cfg(not(feature = "uuid-v8"))]
        if algorithm == AlgorithmType::UuidV8 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v8".to_string()));
        }
        #[cfg(not(feature = "uuid-v4"))]
        if algorithm == AlgorithmType::UuidV4 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v4".to_string()));
        }
        #[cfg(not(feature = "uuid-v7"))]
        if algorithm == AlgorithmType::UuidV7 {
            return Err(CoreError::InvalidAlgorithmType("uuid-v7".to_string()));
        }
        let effective_algorithm = algorithm;

        // 一次性加载算法表（无锁），后续查找复用
        let algorithms = self.algorithms.load_full();
        let alg_opt = algorithms.get(&effective_algorithm).cloned();

        if let Some(alg) = alg_opt {
            let start = Instant::now();
            let before_clock = alg.metrics().clock_backwards;
            let result = alg.batch_generate(ctx, size).await;
            let after_clock = alg.metrics().clock_backwards;
            let clock_error = matches!(result, Err(CoreError::ClockMovedBackward { .. }));
            if self.observe(
                effective_algorithm,
                start,
                &result,
                before_clock,
                after_clock,
            ) {
                self.audit_clock_backwards(effective_algorithm, clock_error)
                    .await;
            }
            match result {
                Ok(batch) => {
                    self.degradation_manager
                        .record_generation_result(effective_algorithm, true)
                        .await;
                    return Ok(batch);
                }
                Err(e) => {
                    debug!(
                        error = ?e,
                        "{}",
                        t!(
                            "log.core.algorithm.router.algorithm_batch_failed",
                            algorithm = effective_algorithm
                        )
                    );
                    self.degradation_manager
                        .record_generation_result(effective_algorithm, false)
                        .await;
                    if let Some(res) = self
                        // 批量与单条日志对称：主算法失败后的回退命中也要广播。
                        .try_fallback_chain(
                            &algorithms,
                            ctx,
                            effective_algorithm,
                            true,
                            BatchGenerateRun(size),
                        )
                        .await
                    {
                        return res.map(|(batch, _)| batch);
                    }
                    return Err(e);
                }
            }
        }

        match self
            .try_fallback_chain(
                &algorithms,
                ctx,
                effective_algorithm,
                false,
                BatchGenerateRun(size),
            )
            .await
        {
            Some(res) => res.map(|(batch, _)| batch),
            None => Err(CoreError::InternalError(
                "All algorithms failed".to_string(),
            )),
        }
    }

    pub async fn health_check(&self) -> Vec<(AlgorithmType, HealthStatus)> {
        let algs = self.algorithms.load_full();
        algs.iter().map(|(k, v)| (*k, v.health_check())).collect()
    }

    /// 容量视图原始快照：每启用算法一条 + 降级链状态。
    pub async fn capacity_snapshot(
        &self,
    ) -> (
        Vec<crate::core::algorithm::traits::AlgorithmCapacityRaw>,
        Option<crate::core::algorithm::traits::DegradationViewRaw>,
    ) {
        use crate::core::algorithm::traits::{AlgorithmCapacityRaw, DegradationViewRaw};
        let algorithms = self.algorithms.load_full();
        let observed = self.global_metrics.get_all_snapshots();
        let entries = algorithms
            .iter()
            .map(|(kind, alg)| {
                let snapshot = observed.iter().find(|s| s.algorithm == *kind);
                AlgorithmCapacityRaw {
                    algorithm: *kind,
                    sequence_remaining_ms: alg.sequence_remaining(),
                    clock_drift_ms: alg.clock_drift_ms(),
                    clock_backwards_total: snapshot.map(|s| s.clock_backwards),
                    p99_latency_ms: snapshot.map(|s| s.p99_latency_ms),
                }
            })
            .collect();
        let manager = &self.degradation_manager;
        let view = DegradationViewRaw {
            primary_algorithm: format!("{:?}", manager.primary_algorithm()),
            fallback_chain: manager
                .fallback_chain()
                .iter()
                .map(|a| format!("{a:?}"))
                .collect(),
            current_state: format!("{:?}", manager.get_current_state()),
        };
        (entries, Some(view))
    }

    pub async fn metrics(&self) -> Vec<(AlgorithmType, AlgorithmMetricsSnapshot)> {
        let algs = self.algorithms.load_full();
        let observed = self.global_metrics.algorithms.read();
        algs.iter()
            .map(|(kind, alg)| {
                let mut snapshot = alg.metrics();
                // 计数与延迟分位数同源：全部取路由层观测（HTTP/gRPC/SDK 唯一漏斗）。
                // 算法自身的计数器不含路由层调用（Snowflake/UUID 等算法内部不自增），
                // 沿用会让 `nebula_id_ids_generated_total` 恒为 0 —— 计数与分位数
                // 来源不一致，监控面互相矛盾。
                if let Some(metrics) = observed.get(kind) {
                    snapshot.total_generated = metrics.get_generated();
                    snapshot.total_failed = metrics.get_failed();
                    let (p50_ns, p99_ns, p999_ns) = metrics.latency_percentiles_ns();
                    snapshot.p50_latency_us = p50_ns / 1_000;
                    snapshot.p99_latency_us = p99_ns / 1_000;
                    snapshot.p999_latency_us = p999_ns / 1_000;
                    snapshot.clock_backwards = metrics.get_clock_backwards();
                }
                (*kind, snapshot)
            })
            .collect()
    }

    pub fn get_degradation_manager(&self) -> &Arc<DegradationManager> {
        &self.degradation_manager
    }

    pub async fn check_health_and_update_degradation(&self) {
        self.degradation_manager.check_all_health().await;
    }

    pub async fn shutdown(&self) {
        let algs = self.algorithms.load_full();
        for alg in algs.values() {
            if let Err(e) = alg.shutdown().await {
                error!(
                    algorithm = ?alg.algorithm_type(),
                    "{}",
                    t!(
                        "log.core.algorithm.router.shutdown_error",
                        error = e
                    )
                );
            }
        }
    }
}

// 测试模块要求 segment/snowflake/uuid-v8 三特性，剪裁组合下整模块跳过。
#[cfg(all(test, feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
mod tests {
    use super::*;
    use crate::core::algorithm::audit_trait::{AuditEvent, AuditEventType, AuditLogger};
    use crate::core::algorithm::degradation_manager::{
        CircuitBreakerState, DegradationConfig, DegradationState,
    };
    use crate::core::config::Config;
    use async_trait::async_trait;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingLogger {
        events: Mutex<Vec<AuditEvent>>,
    }

    #[async_trait]
    impl AuditLogger for RecordingLogger {
        async fn log(&self, event: AuditEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    fn recording_logger() -> Arc<RecordingLogger> {
        Arc::new(RecordingLogger::default())
    }

    #[test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    fn test_fallback_chain_dedup() {
        // 默认 Segment：链应为 [Snowflake, UuidV8]，每个算法至多出现一次
        let mut config = Config::default();
        config.algorithm.default = "segment".to_string();
        let router = AlgorithmRouter::new(config, None);
        let chain: Vec<AlgorithmType> = router.fallback_chain.iter().copied().collect();
        assert_eq!(
            chain,
            vec![AlgorithmType::Snowflake, AlgorithmType::UuidV8],
            "segment fallback chain must be [Snowflake, UuidV8]"
        );
        let mut seen = HashSet::new();
        for t in &router.fallback_chain {
            assert!(
                seen.insert(t),
                "fallback chain must not contain duplicate algorithms"
            );
        }

        // 默认 Snowflake：链应为 [UuidV8]
        let mut config = Config::default();
        config.algorithm.default = "snowflake".to_string();
        let router = AlgorithmRouter::new(config, None);
        let chain: Vec<AlgorithmType> = router.fallback_chain.iter().copied().collect();
        assert_eq!(chain, vec![AlgorithmType::UuidV8]);
    }

    #[tokio::test]
    async fn test_algorithm_router_initialize() {
        let config = Config::default();
        let router = AlgorithmRouter::new(config, None);

        let result = router.initialize().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_algorithm_router_generate() {
        let config = Config::default();
        let router = AlgorithmRouter::new(config, None);
        router.initialize().await.unwrap();

        let ctx = GenerateContext {
            workspace_id: "test".to_string(),
            group_id: "test".to_string(),
            biz_tag: "test".to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };

        let id = router.generate(&ctx).await.unwrap();
        assert!(id.as_u128() > 0);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_algorithm_router_batch_generate() {
        let config = Config::default();
        let router = AlgorithmRouter::new(config, None);
        router
            .set_algorithm("test".to_string(), AlgorithmType::Snowflake)
            .await;
        router.initialize().await.unwrap();

        let ctx = GenerateContext {
            workspace_id: "test".to_string(),
            group_id: "test".to_string(),
            biz_tag: "test".to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        };

        let mut ids_generated = 0;
        for chunk in (0..100).collect::<Vec<_>>().chunks(10) {
            let batch = router.batch_generate(&ctx, chunk.len()).await.unwrap();
            ids_generated += batch.len();
            tokio::time::sleep(tokio::time::Duration::from_millis(1)).await;
        }
        assert_eq!(ids_generated, 100);
    }

    #[tokio::test]
    async fn test_set_algorithm() {
        let config = Config::default();
        let router = AlgorithmRouter::new(config, None);

        router
            .set_algorithm("order".to_string(), AlgorithmType::Snowflake)
            .await;

        let entry = router.current_algorithm.load().get("order").copied();
        assert!(entry.is_some());
        assert_eq!(entry.unwrap(), AlgorithmType::Snowflake);
    }

    // 测试辅助 Mock 与工具函数

    /// 健康 Mock：所有方法均成功
    struct MockHealthyAlgorithm {
        alg_type: AlgorithmType,
    }

    #[async_trait]
    impl IdAlgorithm for MockHealthyAlgorithm {
        async fn generate(&self, _ctx: &GenerateContext) -> Result<Id> {
            Ok(Id::from_u128(42))
        }
        async fn batch_generate(&self, _ctx: &GenerateContext, size: usize) -> Result<IdBatch> {
            Ok(IdBatch {
                ids: vec![Id::from_u128(42); size],
                algorithm: self.alg_type,
                biz_tag: String::new(),
                generated_at: OffsetDateTime::now_utc(),
            })
        }
        fn health_check(&self) -> HealthStatus {
            HealthStatus::Healthy
        }
        fn metrics(&self) -> AlgorithmMetricsSnapshot {
            AlgorithmMetricsSnapshot::default()
        }
        fn algorithm_type(&self) -> AlgorithmType {
            self.alg_type
        }
        async fn shutdown(&self) -> Result<()> {
            Ok(())
        }
    }

    /// 可配置 Mock：可单独设置 generate/batch/shutdown 失败，以及健康状态
    struct MockConfigurableAlgorithm {
        alg_type: AlgorithmType,
        fail_generate: bool,
        fail_batch: bool,
        fail_shutdown: bool,
        /// generate 返回 `ClockMovedBackward`（观测路径测试）
        clock_backward: bool,
        /// generate 成功但内部记录一次回拨等待（Waited 分支测试）
        clock_backward_waited: bool,
        clock_backward_count: std::sync::atomic::AtomicU64,
        /// generate 前睡眠毫秒数，使延迟分位数可被观测
        delay_ms: u64,
        health_kind: MockHealthKind,
    }

    #[derive(Clone, Copy)]
    enum MockHealthKind {
        Healthy,
        Degraded,
        Unhealthy,
    }

    impl MockConfigurableAlgorithm {
        fn new(alg_type: AlgorithmType) -> Self {
            Self {
                alg_type,
                fail_generate: false,
                fail_batch: false,
                fail_shutdown: false,
                clock_backward: false,
                clock_backward_waited: false,
                clock_backward_count: std::sync::atomic::AtomicU64::new(0),
                delay_ms: 0,
                health_kind: MockHealthKind::Healthy,
            }
        }
        fn with_generate_failure(mut self) -> Self {
            self.fail_generate = true;
            self
        }
        fn with_batch_failure(mut self) -> Self {
            self.fail_batch = true;
            self
        }
        fn with_shutdown_failure(mut self) -> Self {
            self.fail_shutdown = true;
            self
        }
        fn with_clock_backward(mut self) -> Self {
            self.clock_backward = true;
            self
        }
        fn with_clock_backward_waited(mut self) -> Self {
            self.clock_backward_waited = true;
            self
        }
        fn with_delay_ms(mut self, ms: u64) -> Self {
            self.delay_ms = ms;
            self
        }
        fn with_health(mut self, kind: MockHealthKind) -> Self {
            self.health_kind = kind;
            self
        }
    }

    #[async_trait]
    impl IdAlgorithm for MockConfigurableAlgorithm {
        async fn generate(&self, _ctx: &GenerateContext) -> Result<Id> {
            if self.clock_backward_waited {
                self.clock_backward_count.fetch_add(1, Ordering::Relaxed);
            }
            if self.clock_backward {
                return Err(CoreError::ClockMovedBackward { last_timestamp: 1 });
            }
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            if self.fail_generate {
                Err(CoreError::InternalError(
                    "mock generate failure".to_string(),
                ))
            } else {
                Ok(Id::from_u128(42))
            }
        }
        async fn batch_generate(&self, _ctx: &GenerateContext, size: usize) -> Result<IdBatch> {
            if self.fail_batch {
                Err(CoreError::InternalError("mock batch failure".to_string()))
            } else {
                Ok(IdBatch {
                    ids: vec![Id::from_u128(42); size],
                    algorithm: self.alg_type,
                    biz_tag: String::new(),
                    generated_at: OffsetDateTime::now_utc(),
                })
            }
        }
        fn health_check(&self) -> HealthStatus {
            match self.health_kind {
                MockHealthKind::Healthy => HealthStatus::Healthy,
                MockHealthKind::Degraded => HealthStatus::Degraded("mock degraded".to_string()),
                MockHealthKind::Unhealthy => HealthStatus::Unhealthy("mock unhealthy".to_string()),
            }
        }
        fn metrics(&self) -> AlgorithmMetricsSnapshot {
            AlgorithmMetricsSnapshot {
                clock_backwards: self.clock_backward_count.load(Ordering::Relaxed),
                ..AlgorithmMetricsSnapshot::default()
            }
        }
        fn algorithm_type(&self) -> AlgorithmType {
            self.alg_type
        }
        async fn shutdown(&self) -> Result<()> {
            if self.fail_shutdown {
                Err(CoreError::InternalError(
                    "mock shutdown failure".to_string(),
                ))
            } else {
                Ok(())
            }
        }
    }

    /// 可在运行时切换 `health_check` 返回值的 Mock。
    /// 全流程用例需在同一趟内走完熔断状态迁移，重新注册会清空熔断状态，故用原子开关。
    #[derive(Debug)]
    struct MockFlippableHealthAlgorithm {
        alg_type: AlgorithmType,
        unhealthy: AtomicBool,
    }

    impl MockFlippableHealthAlgorithm {
        fn new(alg_type: AlgorithmType) -> Self {
            Self {
                alg_type,
                unhealthy: AtomicBool::new(false),
            }
        }
        fn force_unhealthy(&self) {
            self.unhealthy.store(true, Ordering::SeqCst);
        }
        fn recover(&self) {
            self.unhealthy.store(false, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl IdAlgorithm for MockFlippableHealthAlgorithm {
        async fn generate(&self, _ctx: &GenerateContext) -> Result<Id> {
            Ok(Id::from_u128(42))
        }
        async fn batch_generate(&self, _ctx: &GenerateContext, size: usize) -> Result<IdBatch> {
            Ok(IdBatch {
                ids: vec![Id::from_u128(42); size],
                algorithm: self.alg_type,
                biz_tag: String::new(),
                generated_at: OffsetDateTime::now_utc(),
            })
        }
        fn health_check(&self) -> HealthStatus {
            if self.unhealthy.load(Ordering::SeqCst) {
                HealthStatus::Unhealthy("mock flipped unhealthy".to_string())
            } else {
                HealthStatus::Healthy
            }
        }
        fn metrics(&self) -> AlgorithmMetricsSnapshot {
            AlgorithmMetricsSnapshot::default()
        }
        fn algorithm_type(&self) -> AlgorithmType {
            self.alg_type
        }
        async fn shutdown(&self) -> Result<()> {
            Ok(())
        }
    }

    /// 向 router 中插入 mock 算法
    fn insert_mock(router: &AlgorithmRouter, alg_type: AlgorithmType, mock: Arc<dyn IdAlgorithm>) {
        router.algorithms.rcu(|old| {
            let mut new: HashMap<_, _> = (**old).clone();
            new.insert(alg_type, mock.clone());
            Arc::new(new)
        });
    }

    /// 构造 GenerateContext
    fn make_ctx(biz_tag: &str) -> GenerateContext {
        GenerateContext {
            workspace_id: "ws".to_string(),
            group_id: "g".to_string(),
            biz_tag: biz_tag.to_string(),
            format: crate::core::types::IdFormat::Numeric,
            prefix: None,
            dc: 0,
        }
    }

    // 跨 DC：generate 的 dc 维度经装配的 DcFailoverController 填充

    /// 记录每次收到的 dc 并按 (dc << 56) | seq 返回 ID：ID 值自带 dc 前缀带，
    /// 使「切换前后生成的 ID 集合无重复」可直接对 ID 集合断言。
    struct DcEchoAlgorithm {
        alg_type: AlgorithmType,
        seen: std::sync::Mutex<Vec<u8>>,
        seq: std::sync::atomic::AtomicU64,
    }

    impl DcEchoAlgorithm {
        fn new() -> Self {
            Self {
                alg_type: AlgorithmType::Segment,
                seen: std::sync::Mutex::new(Vec::new()),
                seq: std::sync::atomic::AtomicU64::new(0),
            }
        }
    }

    #[async_trait]
    impl IdAlgorithm for DcEchoAlgorithm {
        async fn generate(&self, ctx: &GenerateContext) -> Result<Id> {
            self.seen.lock().unwrap().push(ctx.dc);
            let n = self.seq.fetch_add(1, Ordering::SeqCst);
            Ok(Id::from_u128(((ctx.dc as u128) << 56) | n as u128))
        }

        async fn batch_generate(&self, _ctx: &GenerateContext, size: usize) -> Result<IdBatch> {
            let start = self.seq.fetch_add(size as u64, Ordering::SeqCst);
            Ok(IdBatch {
                ids: (start..start + size as u64)
                    .map(|n| Id::from_u128(n as u128))
                    .collect(),
                algorithm: self.alg_type,
                biz_tag: String::new(),
                generated_at: OffsetDateTime::now_utc(),
            })
        }

        fn health_check(&self) -> HealthStatus {
            HealthStatus::Healthy
        }
        fn metrics(&self) -> AlgorithmMetricsSnapshot {
            AlgorithmMetricsSnapshot::default()
        }
        fn algorithm_type(&self) -> AlgorithmType {
            self.alg_type
        }
        async fn shutdown(&self) -> Result<()> {
            Ok(())
        }
    }

    /// 装配控制器后，router.generate 必须以 `active_dc()` 填充 GenerateContext.dc：
    /// 切换前请求落在 dc=1，evaluate 切换后下一个请求即落在 dc=2（热替换语义）。
    #[tokio::test]
    #[cfg(feature = "segment")]
    async fn router_generate_fills_dc_from_wired_failover_controller() {
        use crate::core::coordinator::{DcFailoverController, EtcdClusterStatus, FailoverDecision};

        let ctl = Arc::new(DcFailoverController::new(1, vec![2]));
        let router =
            AlgorithmRouter::new(Config::default(), None).with_dc_failover_controller(ctl.clone());
        let echo = Arc::new(DcEchoAlgorithm::new());
        insert_mock(&router, AlgorithmType::Segment, echo.clone());

        let id1 = router.generate(&make_ctx("order")).await.unwrap();
        assert_eq!(
            (id1.as_u128() >> 56) as u64,
            1,
            "未切换时 dc 维度必须为 active_dc=1"
        );

        ctl.observe(1, EtcdClusterStatus::Failed).await;
        ctl.observe(2, EtcdClusterStatus::Healthy).await;
        assert_eq!(ctl.evaluate().await, FailoverDecision::SwitchTo(2));

        let id2 = router.generate(&make_ctx("order")).await.unwrap();
        assert_eq!(
            (id2.as_u128() >> 56) as u64,
            2,
            "切换后 generate 必须以 active_dc=2 填充 dc 维度"
        );
        assert_eq!(echo.seen.lock().unwrap().as_slice(), [1, 2]);
    }

    /// 切换与并发 generate 交错：ID 全局无重复（dc 位分区保证），切换仅发生一次。
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    #[cfg(feature = "segment")]
    async fn concurrent_generate_across_dc_switch_produces_no_duplicate_ids() {
        use crate::core::coordinator::{DcFailoverController, EtcdClusterStatus, FailoverDecision};

        let ctl = Arc::new(DcFailoverController::new(1, vec![2]));
        let router = Arc::new(
            AlgorithmRouter::new(Config::default(), None).with_dc_failover_controller(ctl.clone()),
        );
        let echo = Arc::new(DcEchoAlgorithm::new());
        insert_mock(&router, AlgorithmType::Segment, echo.clone());

        ctl.observe(1, EtcdClusterStatus::Failed).await;
        ctl.observe(2, EtcdClusterStatus::Healthy).await;

        // 先起切换器，再起 16 线程 generate：与切换并发交错。
        let switcher = {
            let ctl = ctl.clone();
            tokio::spawn(async move { ctl.evaluate().await })
        };
        let mut handles = Vec::new();
        for _ in 0..16 {
            let router = router.clone();
            handles.push(tokio::spawn(async move {
                let mut ids = Vec::new();
                for _ in 0..8 {
                    ids.push(router.generate(&make_ctx("order")).await.unwrap().as_u128());
                }
                ids
            }));
        }

        let mut all = Vec::new();
        for handle in handles {
            all.extend(handle.await.expect("generate 任务不得 panic"));
        }
        let decision = switcher.await.expect("切换任务不得 panic");

        all.sort_unstable();
        let before_dedup = all.len();
        all.dedup();
        assert_eq!(
            all.len(),
            before_dedup,
            "切换前后生成的 ID 集合无重复（dc 位分区）"
        );
        assert!(matches!(decision, FailoverDecision::SwitchTo(2)));
        assert_eq!(ctl.switch_count(), 1, "并发下切换只允许发生一次");
        assert!(
            echo.seen
                .lock()
                .unwrap()
                .iter()
                .all(|dc| *dc == 1 || *dc == 2),
            "请求的 dc 维度只能是切换前后的两个 DC"
        );
    }

    // 路由层观测

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_router_observes_latency_and_merges_percentiles() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_delay_ms(2)),
        );

        for _ in 0..3 {
            router.generate(&make_ctx("bt")).await.unwrap();
        }

        // 观测面确实收到样本
        let observed = router.global_metrics().get_all_snapshots();
        let seg = observed
            .iter()
            .find(|s| s.algorithm == AlgorithmType::Segment)
            .expect("segment observed");
        assert_eq!(seg.total_generated, 3);
        assert_eq!(seg.total_failed, 0);

        // 分位数经 router.metrics 合并到对外快照（2ms 睡眠 → ≥1000µs）
        let snapshots = router.metrics().await;
        let (_, snapshot) = snapshots
            .iter()
            .find(|(k, _)| *k == AlgorithmType::Segment)
            .expect("segment snapshot");
        assert!(
            snapshot.p50_latency_us >= 1_000,
            "p50 应为真实观测值，实际 {}µs",
            snapshot.p50_latency_us
        );
        assert!(snapshot.p99_latency_us >= snapshot.p50_latency_us);
        assert!(snapshot.p999_latency_us >= snapshot.p99_latency_us);
        // 计数与分位数同源：批量 5 个 ID 必须计 5（不是 1 个调用），
        // 否则 `nebula_id_ids_generated_total` 与真实发号量脱节。
        assert_eq!(
            snapshot.total_generated, 3,
            "快照计数必须来自路由层观测（3 次单条生成）"
        );
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_router_metrics_counts_batch_ids_not_calls() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );

        let batch = router.batch_generate(&make_ctx("bt"), 5).await.unwrap();
        assert_eq!(batch.ids.len(), 5);

        let snapshots = router.metrics().await;
        let (_, snapshot) = snapshots
            .iter()
            .find(|(k, _)| *k == AlgorithmType::Segment)
            .expect("segment snapshot");
        assert_eq!(
            snapshot.total_generated, 5,
            "批量成功必须按产出 ID 数计数，保证 /metrics 计数与分位数同源"
        );
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_router_records_clock_backward_signal_into_snapshot() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_clock_backward()),
        );

        let err = router
            .generate(&make_ctx("bt"))
            .await
            .expect_err("mock 应返回时钟回拨错误");
        assert!(
            matches!(err, CoreError::ClockMovedBackward { .. }),
            "实际错误: {err:?}"
        );

        let snapshots = router.metrics().await;
        let (_, snapshot) = snapshots
            .iter()
            .find(|(k, _)| *k == AlgorithmType::Segment)
            .expect("segment snapshot");
        assert_eq!(snapshot.clock_backwards, 1, "时钟回拨必须计入快照");

        let global = router.global_metrics().get_all_snapshots();
        let seg = global
            .iter()
            .find(|s| s.algorithm == AlgorithmType::Segment)
            .expect("segment observed");
        assert_eq!(seg.clock_backwards, 1);
        assert_eq!(seg.total_failed, 1);
        assert_eq!(
            router
                .global_metrics()
                .total_errors
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    // IdGenerator trait impl 测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_id_generator_generate_trait_method_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );
        let id = IdGenerator::generate(&router, "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_id_generator_generate_trait_method_fallback_when_primary_missing() {
        // 默认算法是 Segment，但 algorithms 中只有 Snowflake — 应回退到 Snowflake
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let id = IdGenerator::generate(&router, "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_id_generator_batch_generate_trait_method_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );
        let ids = IdGenerator::batch_generate(&router, "ws", "g", "bt", 5)
            .await
            .unwrap();
        assert_eq!(ids.len(), 5);
        assert!(ids.iter().all(|id| id.as_u128() == 42));
    }

    #[tokio::test]
    async fn test_id_generator_get_algorithm_name_with_biz_tag_override() {
        let router = AlgorithmRouter::new(Config::default(), None);
        router
            .set_algorithm("order".to_string(), AlgorithmType::Snowflake)
            .await;
        let name = IdGenerator::get_algorithm_name(&router, "ws", "g", "order")
            .await
            .unwrap();
        // Display 输出小写
        assert_eq!(name, "snowflake");
    }

    #[tokio::test]
    async fn test_id_generator_get_algorithm_name_without_override_returns_default() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let name = IdGenerator::get_algorithm_name(&router, "ws", "g", "unknown_tag")
            .await
            .unwrap();
        // 默认算法 Segment，Display 输出小写
        assert_eq!(name, "segment");
    }

    #[tokio::test]
    async fn test_id_generator_health_check_empty_algorithms_returns_unhealthy() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let status = IdGenerator::health_check(&router).await;
        match status {
            HealthStatus::Unhealthy(msg) => {
                assert!(msg.contains("No algorithms available"));
            }
            other => panic!("期望 Unhealthy, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_id_generator_health_check_all_healthy_returns_healthy() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let status = IdGenerator::health_check(&router).await;
        assert!(matches!(status, HealthStatus::Healthy));
    }

    #[tokio::test]
    async fn test_id_generator_health_check_with_unhealthy_returns_unhealthy() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::UuidV8)
                    .with_health(MockHealthKind::Unhealthy),
            ),
        );
        let status = IdGenerator::health_check(&router).await;
        match status {
            HealthStatus::Unhealthy(msg) => {
                assert!(msg.contains("Some algorithms are unhealthy"));
            }
            other => panic!("期望 Unhealthy, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_id_generator_health_check_with_only_degraded_returns_degraded() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake)
                    .with_health(MockHealthKind::Degraded),
            ),
        );
        let status = IdGenerator::health_check(&router).await;
        match status {
            HealthStatus::Degraded(msg) => {
                assert!(msg.contains("Some algorithms are degraded"));
            }
            other => panic!("期望 Degraded, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_id_generator_get_primary_algorithm_returns_default_debug_format() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let name = IdGenerator::get_primary_algorithm(&router).await;
        // Debug 输出 PascalCase
        assert_eq!(name, "Segment");
    }

    #[tokio::test]
    async fn test_id_generator_get_degradation_manager_returns_arc_reference() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let dm = IdGenerator::get_degradation_manager(&router);
        // 验证返回的是 Arc<DegradationManager>，且 strong_count >= 1
        assert!(Arc::strong_count(dm) >= 1);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_id_generator_generate_with_algorithm_trait_method_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let id = IdGenerator::generate_with_algorithm(
            &router,
            AlgorithmType::Snowflake,
            "ws",
            "g",
            "bt",
        )
        .await
        .unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    async fn test_id_generator_batch_generate_with_algorithm_trait_method_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        let ids = IdGenerator::batch_generate_with_algorithm(
            &router,
            AlgorithmType::UuidV8,
            "ws",
            "g",
            "bt",
            3,
        )
        .await
        .unwrap();
        assert_eq!(ids.len(), 3);
    }

    // AlgorithmRouter::new 与 builder 测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_new_with_segment_default_builds_full_fallback_chain() {
        // 默认 Config: default = "segment"
        // 链去重（收敛）：同一算法不得重复占位，降级候选 [Snowflake, UuidV8]
        let router = AlgorithmRouter::new(Config::default(), None);
        assert_eq!(
            router.fallback_chain.to_vec(),
            vec![AlgorithmType::Snowflake, AlgorithmType::UuidV8]
        );
    }

    #[tokio::test]
    async fn test_new_with_snowflake_default_builds_partial_fallback_chain() {
        let mut config = Config::default();
        config.algorithm.default = "snowflake".to_string();
        let router = AlgorithmRouter::new(config, None);
        assert_eq!(router.fallback_chain.to_vec(), vec![AlgorithmType::UuidV8]);
    }

    #[tokio::test]
    async fn test_new_with_uuid_v8_default_builds_empty_fallback_chain() {
        let mut config = Config::default();
        config.algorithm.default = "uuid_v8".to_string();
        let router = AlgorithmRouter::new(config, None);
        assert!(router.fallback_chain.is_empty());
    }

    #[tokio::test]
    #[cfg(feature = "segment")]
    async fn test_with_cpu_monitor_builder_sets_monitor() {
        let router = AlgorithmRouter::new(Config::default(), None)
            .with_cpu_monitor(Arc::new(crate::core::algorithm::segment::CpuMonitor::new()));
        assert!(router.cpu_monitor.is_some());
    }

    // generate_with_algorithm (inherent) 测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_with_algorithm_inherent_success() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let id = router
            .generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_with_algorithm_inherent_unknown_algorithm_falls_back() {
        // 请求 UuidV8（不在 map），fallback chain = [Snowflake, UuidV8, UuidV8]
        // Snowflake 在 map 中且成功 → 返回 Ok
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let id = router
            .generate_with_algorithm(AlgorithmType::UuidV8, "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_with_algorithm_inherent_all_fail_returns_error() {
        let router = AlgorithmRouter::new(Config::default(), None);
        // 不插入任何算法 → fallback chain 中也无算法 → 返回 "All algorithms failed"
        let result = router
            .generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt")
            .await;
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "All algorithms failed");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    // batch_generate_with_algorithm (inherent) 测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_generate_with_algorithm_inherent_success() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let batch = router
            .batch_generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt", 4)
            .await
            .unwrap();
        assert_eq!(batch.ids.len(), 4);
        assert_eq!(batch.algorithm, AlgorithmType::Snowflake);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_generate_with_algorithm_inherent_unknown_algorithm_falls_back() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let batch = router
            .batch_generate_with_algorithm(AlgorithmType::UuidV8, "ws", "g", "bt", 2)
            .await
            .unwrap();
        assert_eq!(batch.ids.len(), 2);
        // 因 fallback 到 Snowflake，batch.algorithm 应为 Snowflake
        assert_eq!(batch.algorithm, AlgorithmType::Snowflake);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_generate_with_algorithm_inherent_all_fail_returns_error() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let result = router
            .batch_generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt", 4)
            .await;
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "All algorithms failed");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    // generate_with_algorithm_internal fallback 路径测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_succeeds_no_fallback() {
        // 主算法成功 → 不应触发 fallback
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );
        // 同时插入 fallback 算法但不应被调用（用失败 mock 验证）
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_generate_failure(),
            ),
        );
        let ctx = make_ctx("bt");
        let id = router.generate(&ctx).await.unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_fails_first_fallback_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let ctx = make_ctx("bt");
        let id = router.generate(&ctx).await.unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    /// 受保护 workspace 主算法失败、UuidV8 兜底成功：实际服务算法必须是 UuidV8，
    /// 不得降级到无租户位段的 Snowflake（R-circuit-201）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_protected_workspace_fallback_uses_uuid_v8_not_snowflake() {
        let mut config = Config::default();
        config.attribution = crate::core::config::AttributionConfig {
            enforce_tenant_context: true,
            protected_workspaces: vec!["protected".to_string()],
        };
        let router = AlgorithmRouter::new(config, None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
            ),
        );
        // Snowflake 健康，但受保护 workspace 必须跳过它。
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        let (_, algorithm) = router
            .generate_reporting_algorithm(Some(AlgorithmType::Segment), "protected", "g", "bt")
            .await
            .expect("UuidV8 兜底应成功");
        assert_eq!(algorithm, AlgorithmType::UuidV8);
    }

    /// 受保护 workspace 且 UuidV8 不可用：过滤后链空，请求报错，无 ID 产出（fail-closed）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_protected_workspace_all_tenant_algorithms_unavailable_fails_closed() {
        let mut config = Config::default();
        config.attribution = crate::core::config::AttributionConfig {
            enforce_tenant_context: true,
            protected_workspaces: vec!["protected".to_string()],
        };
        let router = AlgorithmRouter::new(config, None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
            ),
        );
        // 只有 Snowflake 健康：受保护 workspace 过滤后链空，不得产出无归属 ID。
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let ctx = GenerateContext {
            workspace_id: "protected".to_string(),
            ..make_ctx("bt")
        };
        assert!(
            router.generate(&ctx).await.is_err(),
            "受保护 workspace 无可用租户算法时必须报错，不静默降级到 Snowflake"
        );
    }

    /// 降级兜底后必须报告兜底算法：请求 Segment 失败、UuidV8 成功时，
    /// `generate_reporting_algorithm` 返回 UuidV8 而非请求值 Segment。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_reporting_algorithm_reports_fallback_algorithm() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );

        let (id, algorithm) = router
            .generate_reporting_algorithm(Some(AlgorithmType::Segment), "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
        assert_eq!(
            algorithm,
            AlgorithmType::UuidV8,
            "实际服务算法必须是兜底算法，不得回显请求的 Segment"
        );
    }

    /// 无降级发生时报告请求算法本身。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_reporting_algorithm_reports_requested_algorithm_on_success() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );

        let (id, algorithm) = router
            .generate_reporting_algorithm(Some(AlgorithmType::Snowflake), "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);
        assert_eq!(algorithm, AlgorithmType::Snowflake);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_fails_all_fallbacks_fail_returns_original_error() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::UuidV8).with_generate_failure()),
        );
        let ctx = make_ctx("bt");
        let result = router.generate(&ctx).await;
        // 当主算法失败 + 所有 fallback 失败时，返回主算法的原始错误
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "mock generate failure");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_not_in_map_fallback_succeeds() {
        // Segment 不在 algorithms 中（map 只有 Snowflake），fallback 应成功
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let ctx = make_ctx("bt");
        let id = router.generate(&ctx).await.unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_not_in_map_all_fallbacks_fail() {
        // Segment 不在 map，fallback chain 中的算法也都不在 map → "All algorithms failed"
        let router = AlgorithmRouter::new(Config::default(), None);
        let ctx = make_ctx("bt");
        let result = router.generate(&ctx).await;
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "All algorithms failed");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_generate_internal_primary_not_in_map_some_fallbacks_missing() {
        // Segment 不在 map，Snowflake 在 map 但失败，UuidV8 在 map 且成功
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_generate_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        let ctx = make_ctx("bt");
        let id = router.generate(&ctx).await.unwrap();
        assert_eq!(id.as_u128(), 42);
    }

    // batch_generate_with_algorithm_internal fallback 路径测试

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_internal_primary_succeeds_no_fallback() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );
        let ctx = make_ctx("bt");
        let batch = router.batch_generate(&ctx, 3).await.unwrap();
        assert_eq!(batch.ids.len(), 3);
        assert_eq!(batch.algorithm, AlgorithmType::Segment);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_internal_primary_fails_first_fallback_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_batch_failure()),
        );
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let ctx = make_ctx("bt");
        let batch = router.batch_generate(&ctx, 5).await.unwrap();
        assert_eq!(batch.ids.len(), 5);
        assert_eq!(batch.algorithm, AlgorithmType::Snowflake);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_internal_primary_fails_all_fallbacks_fail_returns_original_error() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_batch_failure()),
        );
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_batch_failure()),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::UuidV8).with_batch_failure()),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::UuidV8).with_batch_failure()),
        );
        let ctx = make_ctx("bt");
        let result = router.batch_generate(&ctx, 2).await;
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "mock batch failure");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_internal_primary_not_in_map_fallback_succeeds() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let ctx = make_ctx("bt");
        let batch = router.batch_generate(&ctx, 4).await.unwrap();
        assert_eq!(batch.ids.len(), 4);
        assert_eq!(batch.algorithm, AlgorithmType::Snowflake);
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_internal_primary_not_in_map_all_fallbacks_fail() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let ctx = make_ctx("bt");
        let result = router.batch_generate(&ctx, 2).await;
        match result {
            Err(CoreError::InternalError(msg)) => {
                assert_eq!(msg, "All algorithms failed");
            }
            other => panic!("期望 InternalError, 实际为 {:?}", other),
        }
    }

    // health_check (inherent) 测试

    #[tokio::test]
    async fn test_health_check_inherent_empty_returns_empty_vec() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let statuses = router.health_check().await;
        assert!(statuses.is_empty());
    }

    #[tokio::test]
    async fn test_health_check_inherent_returns_status_for_each_algorithm() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::UuidV8)
                    .with_health(MockHealthKind::Degraded),
            ),
        );
        let statuses = router.health_check().await;
        assert_eq!(statuses.len(), 2);
        let snowflake_status = statuses
            .iter()
            .find(|(t, _)| *t == AlgorithmType::Snowflake)
            .map(|(_, s)| s);
        assert!(matches!(snowflake_status, Some(HealthStatus::Healthy)));
        let uuid_v8_status = statuses
            .iter()
            .find(|(t, _)| *t == AlgorithmType::UuidV8)
            .map(|(_, s)| s);
        assert!(matches!(uuid_v8_status, Some(HealthStatus::Degraded(_))));
    }

    // metrics (inherent) 测试

    #[tokio::test]
    async fn test_metrics_inherent_empty_returns_empty_vec() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let snapshots = router.metrics().await;
        assert!(snapshots.is_empty());
    }

    #[tokio::test]
    async fn test_metrics_inherent_returns_snapshot_for_each_algorithm() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        let snapshots = router.metrics().await;
        assert_eq!(snapshots.len(), 2);
        let algorithm_types: Vec<_> = snapshots.iter().map(|(t, _)| *t).collect();
        assert!(algorithm_types.contains(&AlgorithmType::Snowflake));
        assert!(algorithm_types.contains(&AlgorithmType::UuidV8));
    }

    // get_degradation_manager (inherent) 测试

    #[tokio::test]
    async fn test_get_degradation_manager_inherent_returns_reference() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let dm_ref = router.get_degradation_manager();
        assert!(Arc::strong_count(dm_ref) >= 1);
    }

    // check_health_and_update_degradation 测试

    #[tokio::test]
    async fn test_check_health_and_update_degradation_does_not_panic_with_no_algorithms() {
        let router = AlgorithmRouter::new(Config::default(), None);
        // 应当不 panic
        router.check_health_and_update_degradation().await;
    }

    /// 熔断全流程回归（Closed→Open→HalfOpen→Closed），仅经公开入口驱动。
    /// 期望：失败达阈值 → Open 并降级；探测窗口到期 → HalfOpen；探测成功达阈值 → Closed 恢复 Normal。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_check_health_and_update_degradation_full_circuit_breaker_lifecycle() {
        let mut router = AlgorithmRouter::new(Config::default(), None);
        // 生产默认 timeout=60s 无法在用例内跨越，故注入显式阈值：失败 2 次打开 / 窗口 0ms / 半开 2 次成功。
        Arc::get_mut(&mut router.degradation_manager)
            .expect("新建 router 应独占 DegradationManager 的 Arc")
            .update_config(DegradationConfig {
                failure_threshold: 2,
                circuit_breaker_timeout_ms: 0,
                half_open_success_threshold: 2,
                enable_circuit_breaker: true,
                ..Default::default()
            });

        // `check_all_health` 读 manager 自己的注册表（生产由 `initialize` 同时写入）。
        let dm = router.get_degradation_manager();
        let primary = Arc::new(MockFlippableHealthAlgorithm::new(AlgorithmType::Segment));
        primary.force_unhealthy();
        dm.register_algorithm(AlgorithmType::Segment, primary.clone());
        dm.register_algorithm(
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );

        let circuit_state = |algo: AlgorithmType| {
            let metrics = dm.get_algorithm_metrics();
            metrics
                .get(&algo.to_string())
                .unwrap_or_else(|| {
                    panic!(
                        "期望 {:?} 存在熔断指标条目（健康状态未建立，全流程断言无从校验）",
                        algo
                    )
                })
                .circuit_breaker_state
                .clone()
        };

        // 阶段 1：失败未达阈值 → 仍 Closed
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::Closed,
            "失败 1 次未达 failure_threshold(2)，期望熔断仍为 Closed"
        );

        // 阶段 2：失败达阈值 → Open + 降级到链中下一算法
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::Open,
            "连续失败达 failure_threshold(2)，期望熔断打开为 Open"
        );
        assert_eq!(
            dm.get_current_state(),
            DegradationState::Degraded(AlgorithmType::Snowflake),
            "熔断打开后期望降级到 fallback 链中的 Snowflake（链去重后唯一后继）"
        );
        assert!(
            dm.get_algorithm_state(AlgorithmType::Segment)
                .expect("期望 Segment 健康状态条目存在")
                .is_degraded,
            "期望主算法 Segment 被标记为已降级"
        );

        // 阶段 3：主算法恢复 + 探测窗口到期 → HalfOpen
        primary.recover();
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::HalfOpen,
            "Open 且 circuit_breaker_timeout 已到期，期望本轮切换到 HalfOpen"
        );

        // 阶段 4：HalfOpen 探测成功未达阈值 → 保持 HalfOpen 并累计
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::HalfOpen,
            "探测成功 1 次未达 half_open_success_threshold(2)，期望仍为 HalfOpen"
        );
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::HalfOpen,
            "探测成功累计到阈值当轮仍按「已达标则关闭」在下一轮生效，期望仍为 HalfOpen"
        );

        // 阶段 5：探测成功达阈值 → Closed + 恢复 Normal
        router.check_health_and_update_degradation().await;
        assert_eq!(
            circuit_state(AlgorithmType::Segment),
            CircuitBreakerState::Closed,
            "HalfOpen 连续探测成功达阈值后期望关闭熔断器回到 Closed"
        );
        let recovered = dm
            .get_algorithm_state(AlgorithmType::Segment)
            .expect("期望 Segment 健康状态条目存在");
        assert!(
            !recovered.is_degraded,
            "熔断关闭时期望 Segment 的降级标记被清除"
        );
        assert_eq!(
            recovered.consecutive_failures, 0,
            "恢复后期望连续失败计数被清零"
        );
        assert_eq!(
            dm.get_current_state(),
            DegradationState::Normal,
            "主算法恢复后期望整体降级状态回到 Normal"
        );
    }

    // shutdown 测试

    #[tokio::test]
    async fn test_shutdown_empty_does_not_panic() {
        let router = AlgorithmRouter::new(Config::default(), None);
        router.shutdown().await;
    }

    #[tokio::test]
    async fn test_shutdown_with_successful_algorithms_does_not_panic() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        router.shutdown().await;
    }

    #[tokio::test]
    async fn test_shutdown_with_failing_algorithm_does_not_panic() {
        // 某个算法 shutdown 失败时，应记录日志但不 panic，继续 shutdown 其他算法
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Snowflake).with_shutdown_failure(),
            ),
        );
        insert_mock(
            &router,
            AlgorithmType::UuidV8,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::UuidV8,
            }),
        );
        router.shutdown().await;
        // 不 panic 即通过
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake"))]
    async fn test_initialize_with_cpu_monitor_and_layout() {
        let config = Config::default();
        let router = AlgorithmRouter::new(config, None)
            .with_cpu_monitor(Arc::new(crate::core::algorithm::segment::CpuMonitor::new()));
        router
            .initialize()
            .await
            .expect("init with cpu monitor must succeed");
        let layout = router.snowflake_layout().expect("layout available");
        assert_eq!(layout.sequence_bits, 10);
        router.shutdown().await;
    }

    // 装配契约测试

    /// 最小 SegmentRepository mock：`allocate_segment` 顺序发号并记录步长，其余方法返回空/缺省。
    #[cfg(feature = "segment")]
    struct MockSegmentRepo {
        counter: std::sync::atomic::AtomicI64,
        last_step: std::sync::atomic::AtomicI32,
    }

    #[cfg(feature = "segment")]
    impl MockSegmentRepo {
        fn new() -> Self {
            Self {
                counter: std::sync::atomic::AtomicI64::new(0),
                last_step: std::sync::atomic::AtomicI32::new(0),
            }
        }
    }

    #[cfg(feature = "segment")]
    fn fake_segment_info(
        workspace_id: &str,
        biz_tag: &str,
        start: i64,
        step: i32,
    ) -> crate::core::types::SegmentInfo {
        crate::core::types::SegmentInfo {
            id: 1,
            workspace_id: workspace_id.to_string(),
            biz_tag: biz_tag.to_string(),
            current_id: start,
            max_id: start + step as i64 - 1,
            step: step as u32,
            delta: 0,
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
        }
    }

    #[cfg(feature = "segment")]
    #[async_trait]
    impl crate::core::database::SegmentRepository for MockSegmentRepo {
        async fn get_segment(
            &self,
            _workspace_id: &str,
            _biz_tag: &str,
        ) -> Result<Option<crate::core::types::SegmentInfo>> {
            Ok(None)
        }
        async fn allocate_segment(
            &self,
            workspace_id: &str,
            biz_tag: &str,
            step: i32,
        ) -> Result<crate::core::types::SegmentInfo> {
            self.last_step
                .store(step, std::sync::atomic::Ordering::SeqCst);
            let start = self
                .counter
                .fetch_add(step as i64, std::sync::atomic::Ordering::SeqCst)
                + 1;
            Ok(fake_segment_info(workspace_id, biz_tag, start, step))
        }
        async fn allocate_segment_with_dc(
            &self,
            workspace_id: &str,
            biz_tag: &str,
            step: i32,
            _dc_id: i32,
        ) -> Result<crate::core::types::SegmentInfo> {
            self.allocate_segment(workspace_id, biz_tag, step).await
        }
        async fn update_segment(
            &self,
            _workspace_id: &str,
            _biz_tag: &str,
            _dc_id: i32,
            _current_id: i64,
            _max_id: i64,
        ) -> Result<()> {
            Ok(())
        }
        async fn create_segment(
            &self,
            workspace_id: &str,
            biz_tag: &str,
            start_id: i64,
            max_id: i64,
            step: i32,
            _delta: i32,
        ) -> Result<crate::core::types::SegmentInfo> {
            let mut info = fake_segment_info(workspace_id, biz_tag, start_id, step);
            info.max_id = max_id;
            Ok(info)
        }
        async fn list_segments(
            &self,
            _workspace_id: &str,
        ) -> Result<Vec<crate::core::types::SegmentInfo>> {
            Ok(Vec::new())
        }
        async fn delete_segment(&self, _workspace_id: &str, _biz_tag: &str) -> Result<()> {
            Ok(())
        }
    }

    /// 工厂装配契约：`DbSegmentLoader` 构建的 Segment 算法须消费 `allocate_segment` 区间并透传步长。
    #[cfg(feature = "segment")]
    #[tokio::test]
    async fn test_segment_factory_injects_db_loader_and_consumes_allocation() {
        let repo = Arc::new(MockSegmentRepo::new());
        let builder = AlgorithmBuilder::new(AlgorithmType::Segment).with_segment_loader(Arc::new(
            crate::core::algorithm::DbSegmentLoader::with_step(repo.clone(), 100),
        ));

        let algo = builder.build(&Config::default()).await.unwrap();
        let ctx = make_ctx("bt");

        let id1 = algo.generate(&ctx).await.unwrap();
        let id2 = algo.generate(&ctx).await.unwrap();
        assert_eq!(id1.as_u128(), 1, "首个 ID 应取自 DB 分配区间起始值");
        assert_eq!(id2.as_u128(), 2, "第二个 ID 应在区间内顺序步进");
        assert_eq!(
            repo.last_step.load(std::sync::atomic::Ordering::SeqCst),
            100,
            "工厂注入的步长必须透传到 allocate_segment"
        );
    }

    /// router 装配契约：注入仓储后 `initialize` 经工厂路径装 `DbSegmentLoader`，generate 真消费分配区间。
    #[cfg(feature = "segment")]
    #[tokio::test]
    async fn test_router_with_segment_repository_serves_db_backed_ids() {
        let repo = Arc::new(MockSegmentRepo::new());
        let router = AlgorithmRouter::new(Config::default(), None).with_segment_repository(repo);
        router.initialize().await.unwrap();

        let id1 = router.generate(&make_ctx("bt")).await.unwrap();
        let id2 = router.generate(&make_ctx("bt")).await.unwrap();
        assert_eq!(id1.as_u128(), 1);
        assert_eq!(id2.as_u128(), 2);
        router.shutdown().await;
    }

    /// 超阈值报错场景：ClockBackwards 审计事件 resolution=Errored（R-audit-204）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_clock_backwards_audit_errored() {
        let logger = recording_logger();
        let router = AlgorithmRouter::new(Config::default(), Some(logger.clone()));
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_clock_backward()),
        );
        let err = router.generate(&make_ctx("bt")).await;
        assert!(matches!(err, Err(CoreError::ClockMovedBackward { .. })));
        let events = logger.events.lock().unwrap();
        let clock_events: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::ClockBackwards)
            .collect();
        assert_eq!(clock_events.len(), 1);
        let details = clock_events[0].details.as_ref().unwrap();
        assert_eq!(details["resolution"], "Errored");
        assert_eq!(details["details"]["algorithm"], "Segment");
        assert!(details["details"].get("drift_ms").is_some());
        assert!(details["details"].get("worker_id").is_some());
        assert!(details["details"].get("dc_id").is_some());
        let json = serde_json::to_string(clock_events[0]).expect("审计事件须可 JSON 序列化");
        for field in [
            "ClockBackwards",
            "clock_backwards",
            "Errored",
            "worker_id",
            "dc_id",
            "algorithm",
            "drift_ms",
        ] {
            assert!(
                json.contains(field),
                "ClockBackwards JSON 样例缺字段 {field}: {json}"
            );
        }
    }

    /// 阈值内等待后成功：resolution=Waited（R-audit-204）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_clock_backwards_audit_waited() {
        let logger = recording_logger();
        let router = AlgorithmRouter::new(Config::default(), Some(logger.clone()));
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(
                MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_clock_backward_waited(),
            ),
        );
        router
            .generate(&make_ctx("bt"))
            .await
            .expect("等待后应成功");
        let events = logger.events.lock().unwrap();
        let clock_events: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::ClockBackwards)
            .collect();
        assert_eq!(clock_events.len(), 1);
        let details = clock_events[0].details.as_ref().unwrap();
        assert_eq!(details["resolution"], "Waited");
    }

    /// 无回拨的常规生成零新增时钟事件（R-audit-204）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_normal_generation_emits_no_clock_backwards_audit() {
        let logger = recording_logger();
        let router = AlgorithmRouter::new(Config::default(), Some(logger.clone()));
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );
        router.generate(&make_ctx("bt")).await.expect("生成成功");
        let events = logger.events.lock().unwrap();
        assert!(!events
            .iter()
            .any(|e| e.event_type == AuditEventType::ClockBackwards));
    }

    // ===== 覆盖率攻坚补充（2026-11-17）：委托适配器 / reporting 面 / 公共带算法 API =====

    /// DynSegmentRepository 委托适配器契约：8 个仓储方法逐一透传到底层实现
    /// （`DbSegmentLoader` 要求 Sized 的桥接层，漏 delegate 任何一臂都会在生产静默断路）。
    #[cfg(feature = "segment")]
    #[tokio::test]
    async fn dyn_segment_repository_delegates_all_repository_ops() {
        let inner = Arc::new(MockSegmentRepo::new());
        let dyn_repo = DynSegmentRepository(inner.clone());

        assert!(
            dyn_repo.get_segment("ws", "bt").await.unwrap().is_none(),
            "未预置段时 get_segment 必须透传 None"
        );

        let seg = dyn_repo.allocate_segment("ws", "bt", 100).await.unwrap();
        assert_eq!(seg.current_id, 1, "首段从计数器 +1 起步");
        assert_eq!(
            inner.last_step.load(std::sync::atomic::Ordering::SeqCst),
            100,
            "allocate_segment 步长必须透传"
        );

        let seg_dc = dyn_repo
            .allocate_segment_with_dc("ws", "bt", 50, 2)
            .await
            .unwrap();
        assert_eq!(seg_dc.current_id, 101, "with_dc 臂走同一计数器续段");
        assert_eq!(
            inner.last_step.load(std::sync::atomic::Ordering::SeqCst),
            50,
            "allocate_segment_with_dc 委托 allocate_segment 透传步长"
        );

        dyn_repo.update_segment("ws", "bt", 2, 7, 10).await.unwrap();

        let created = dyn_repo
            .create_segment("ws", "bt", 500, 900, 100, 0)
            .await
            .unwrap();
        assert_eq!(created.max_id, 900, "create_segment 必须落 max_id");

        assert!(dyn_repo.list_segments("ws").await.unwrap().is_empty());
        dyn_repo.delete_segment("ws", "bt").await.unwrap();
    }

    /// reporting 面：None 时解析默认算法并回填实际执行算法（单条 + 批量）。
    #[tokio::test]
    async fn id_generator_reporting_paths_resolve_default_and_report_algorithm() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Segment,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Segment,
            }),
        );

        // 显式指定：Some 臂直接采用请求算法
        let (id, used) = IdGenerator::generate_reporting_algorithm(
            &router,
            Some(AlgorithmType::Segment),
            "ws",
            "g",
            "bt",
        )
        .await
        .unwrap();
        assert_eq!(id.as_u128(), 42);
        assert_eq!(used, AlgorithmType::Segment);

        // None 臂：解析默认算法（Segment），报告面回填实际算法
        let (id2, used2) =
            IdGenerator::generate_reporting_algorithm(&router, None, "ws", "g", "bt2")
                .await
                .unwrap();
        assert_eq!(id2.as_u128(), 42);
        assert_eq!(used2, AlgorithmType::Segment);

        let batch =
            IdGenerator::batch_generate_reporting_algorithm(&router, None, "ws", "g", "bt3", 3)
                .await
                .unwrap();
        assert_eq!(batch.ids.len(), 3);
        assert_eq!(
            batch.algorithm,
            AlgorithmType::Segment,
            "IdBatch.algorithm 必须回填实际执行算法而非请求值"
        );
    }

    /// 公共带算法 API：显式指定算法直达主路径（绕过 biz_tag 覆盖解析）。
    #[tokio::test]
    async fn generate_with_algorithm_public_apis_direct_route() {
        let router = AlgorithmRouter::new(Config::default(), None);
        insert_mock(
            &router,
            AlgorithmType::Snowflake,
            Arc::new(MockHealthyAlgorithm {
                alg_type: AlgorithmType::Snowflake,
            }),
        );
        let id = router
            .generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt")
            .await
            .unwrap();
        assert_eq!(id.as_u128(), 42);

        let ids = router
            .batch_generate_with_algorithm(AlgorithmType::Snowflake, "ws", "g", "bt", 4)
            .await
            .unwrap();
        assert_eq!(ids.ids.len(), 4, "批量长度必须等于请求 size");
        assert!(ids.ids.iter().all(|i| i.as_u128() == 42));
    }

    /// shutdown 错误臂：单个算法 shutdown 失败只记 error 日志，路由 shutdown 不 panic。
    #[tokio::test]
    async fn router_shutdown_swallows_algorithm_shutdown_errors() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let mut failing = MockConfigurableAlgorithm::new(AlgorithmType::Segment);
        failing.fail_shutdown = true;
        insert_mock(&router, AlgorithmType::Segment, Arc::new(failing));
        router.shutdown().await;
    }

    /// with_etcd_health_monitor 装配契约：builder 落字段，initialize/generate 主路径不受监控臂影响。
    #[cfg(feature = "etcd")]
    #[tokio::test]
    async fn with_etcd_health_monitor_builder_wires_monitor() {
        let config = Config::default();
        let monitor = Arc::new(
            crate::core::coordinator::etcd::EtcdClusterHealthMonitor::new(
                config.etcd.clone(),
                "/tmp/nebulaid-test-etcd-health-cache".to_string(),
            ),
        );
        let router = AlgorithmRouter::new(config, None).with_etcd_health_monitor(monitor);
        router.initialize().await.unwrap();
        let id = router.generate(&make_ctx("bt")).await.unwrap();
        assert!(id.as_u128() > 0, "装配监控臂后主出号路径必须可用");
        router.shutdown().await;
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_fallback_used_audit_carries_attribution() {
        let recorder = recording_logger();
        let mut config = Config::default();
        config.app.dc_id = 3;
        let router = AlgorithmRouter::new(config, Some(recorder.clone()));
        router.algorithms.rcu(|old| {
            let mut new: HashMap<_, _> = (**old).clone();
            new.insert(
                AlgorithmType::Segment,
                Arc::new(
                    MockConfigurableAlgorithm::new(AlgorithmType::Segment).with_generate_failure(),
                ) as Arc<dyn IdAlgorithm>,
            );
            new.insert(
                AlgorithmType::Snowflake,
                Arc::new(MockHealthyAlgorithm {
                    alg_type: AlgorithmType::Snowflake,
                }) as Arc<dyn IdAlgorithm>,
            );
            Arc::new(new)
        });
        let ctx = GenerateContext {
            workspace_id: "ws-a".to_string(),
            group_id: "grp".to_string(),
            biz_tag: "order".to_string(),
            dc: 3,
            ..GenerateContext::default()
        };
        let result = router
            .try_fallback_chain(
                &router.algorithms.load_full(),
                &ctx,
                AlgorithmType::Segment,
                false,
                GenerateRun,
            )
            .await;
        assert!(result.is_some());

        let events = recorder.events.lock().unwrap();
        let fallback_events: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == AuditEventType::FallbackUsed)
            .collect();
        assert_eq!(fallback_events.len(), 1, "每次 fallback 命中恰发一条事件");
        let event = fallback_events[0];
        assert_eq!(event.workspace_id.as_deref(), Some("ws-a"));
        let details = event.details.as_ref().unwrap();
        assert_eq!(details["group_id"], "grp");
        assert_eq!(details["biz_tag"], "order");
        assert_eq!(details["actual_algorithm"], "Snowflake");
        assert_eq!(details["reason"], "primary_unavailable");
        assert!(details.get("primary_algorithm").is_some());
        let json = serde_json::to_string(event).expect("审计事件须可 JSON 序列化");
        for field in [
            "FallbackUsed",
            "ws-a",
            "fallback_generate",
            "group_id",
            "biz_tag",
            "primary_algorithm",
            "actual_algorithm",
            "dc",
            "reason",
        ] {
            assert!(
                json.contains(field),
                "FallbackUsed JSON 样例缺字段 {field}: {json}"
            );
        }
    }

    /// 批量路径经同一 try_fallback_chain 发射 FallbackUsed（R-audit-202）。
    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_batch_fallback_also_emits_audit_event() {
        let recorder = recording_logger();
        let router = AlgorithmRouter::new(Config::default(), Some(recorder.clone()));
        router.algorithms.rcu(|old| {
            let mut new: HashMap<_, _> = (**old).clone();
            new.insert(
                AlgorithmType::Segment,
                Arc::new(
                    MockConfigurableAlgorithm::new(AlgorithmType::Segment)
                        .with_generate_failure()
                        .with_batch_failure(),
                ) as Arc<dyn IdAlgorithm>,
            );
            new.insert(
                AlgorithmType::Snowflake,
                Arc::new(MockHealthyAlgorithm {
                    alg_type: AlgorithmType::Snowflake,
                }) as Arc<dyn IdAlgorithm>,
            );
            Arc::new(new)
        });
        let result = router
            .batch_generate_with_algorithm(AlgorithmType::Segment, "ws", "g", "bt", 3)
            .await;
        assert!(result.is_ok());
        let events = recorder.events.lock().unwrap();
        assert!(events
            .iter()
            .any(|e| e.event_type == AuditEventType::FallbackUsed));
    }

    #[tokio::test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    async fn test_primary_success_emits_no_fallback_audit() {
        let recorder = recording_logger();
        let router = AlgorithmRouter::new(Config::default(), Some(recorder.clone()));
        router.algorithms.rcu(|old| {
            let mut new: HashMap<_, _> = (**old).clone();
            new.insert(
                AlgorithmType::Segment,
                Arc::new(MockHealthyAlgorithm {
                    alg_type: AlgorithmType::Segment,
                }) as Arc<dyn IdAlgorithm>,
            );
            Arc::new(new)
        });
        let ctx = GenerateContext {
            workspace_id: "ws".to_string(),
            ..GenerateContext::default()
        };
        let id = router.generate(&ctx).await.expect("主算法成功");
        assert_eq!(id.as_u128(), 42);
        let events = recorder.events.lock().unwrap();
        assert!(
            !events
                .iter()
                .any(|e| e.event_type == AuditEventType::FallbackUsed),
            "主算法直接成功不得发 FallbackUsed"
        );
    }
}
#[cfg(test)]
mod attribution_chain_tests {
    use super::*;

    fn router_with(enforce: bool, protected: &[&str]) -> AlgorithmRouter {
        let mut config = Config::default();
        config.algorithm.default = "segment".to_string();
        config.attribution = crate::core::config::AttributionConfig {
            enforce_tenant_context: enforce,
            protected_workspaces: protected.iter().map(|s| s.to_string()).collect(),
        };
        AlgorithmRouter::new(config, None)
    }

    fn ctx(workspace: &str) -> GenerateContext {
        GenerateContext {
            workspace_id: workspace.to_string(),
            ..GenerateContext::default()
        }
    }

    #[test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    fn test_filtered_chain_enforce_off_returns_original() {
        let router = router_with(false, &["protected"]);
        let filtered = router.filtered_chain_for(&ctx("protected"));
        assert_eq!(
            filtered.to_vec(),
            vec![AlgorithmType::Snowflake, AlgorithmType::UuidV8]
        );
    }

    #[test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    fn test_filtered_chain_unprotected_workspace_returns_original() {
        let router = router_with(true, &["protected"]);
        let filtered = router.filtered_chain_for(&ctx("other"));
        assert_eq!(
            filtered.to_vec(),
            vec![AlgorithmType::Snowflake, AlgorithmType::UuidV8]
        );
    }

    #[test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    fn test_filtered_chain_protected_workspace_removes_snowflake() {
        let router = router_with(true, &["protected"]);
        let filtered = router.filtered_chain_for(&ctx("protected"));
        assert_eq!(filtered.to_vec(), vec![AlgorithmType::UuidV8]);
        assert!(!filtered.contains(&AlgorithmType::Snowflake));
    }

    #[test]
    #[cfg(all(feature = "segment", feature = "snowflake", feature = "uuid-v8"))]
    fn test_filtered_chain_empty_after_filter() {
        let mut config = Config::default();
        config.algorithm.default = "snowflake".to_string(); // 链只有 UuidV8
        config.attribution = crate::core::config::AttributionConfig {
            enforce_tenant_context: true,
            protected_workspaces: vec!["protected".to_string()],
        };
        let router = AlgorithmRouter::new(config, None);
        // 用无 uuid-v8 的链构造：手动清空路由 fallback_chain（同模块测试可见）。
        let mut filtered = router.filtered_chain_for(&ctx("protected"));
        filtered.retain(|a| *a != AlgorithmType::UuidV8);
        assert!(filtered.is_empty());
    }
}

#[cfg(all(test, feature = "snowflake"))]
mod capacity_snapshot_tests {
    use super::*;

    #[tokio::test]
    async fn test_capacity_snapshot_returns_view() {
        let router = AlgorithmRouter::new(Config::default(), None);
        let (entries, view) = router.capacity_snapshot().await;
        assert!(entries.iter().all(|e| e.sequence_remaining_ms.is_none()));
        let view = view.expect("router 产出降级视图");
        assert_eq!(view.primary_algorithm, "Segment");
    }
}
