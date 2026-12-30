//! 题库系统
//!
//! 对应 Python Tiku 基类 + 各题库实现
//! 采用 enum 分发模式（与 notification 模块一致），
//! 避免 dyn trait 的复杂性。

pub mod adapter;
pub mod ai;
pub mod answer_check;
pub mod cache;
pub mod like;
pub mod siliconflow;
pub mod yanxi;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use regex::Regex;
use tracing;

use crate::models::config::AppConfig;

/// 缓存编译后的正则
static RE_NUM_PREFIX: OnceLock<Regex> = OnceLock::new();
static RE_SCORE_SUFFIX: OnceLock<Regex> = OnceLock::new();

/// 题库缓存基目录（由 lib.rs setup 时通过 AppHandle.path() 注入），
/// 未注入时回退到环境变量 / 临时目录，确保与 config.json 同一数据根
static TIKU_CACHE_BASE: OnceLock<PathBuf> = OnceLock::new();

/// 由 lib.rs 在 setup 阶段调用，使题库缓存路径与 config.json 同根
pub fn set_cache_base_dir(path: PathBuf) {
    let _ = TIKU_CACHE_BASE.set(path);
}

fn default_cache_base_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("chaoxing-desktop")
}

fn re_num_prefix() -> &'static Regex {
    RE_NUM_PREFIX.get_or_init(|| Regex::new(r"^\d+").unwrap())
}

fn re_score_suffix() -> &'static Regex {
    RE_SCORE_SUFFIX.get_or_init(|| {
        // 匹配中文括号包裹的分数后缀，如 "（1.0分）"
        Regex::new(r"\u{ff08}\d+\.\d+\u{5206}\u{ff09}$").unwrap()
    })
}

pub use ai::BatchQuestion;

/// 题库查询结果
#[derive(Debug, Clone)]
pub struct QueryResult {
    pub answer: Option<String>,
    pub source: String,
}

/// 题库提供者 enum 分发
///
/// 与 notification::NotificationProvider 模式一致，支持多题库按顺序回退
pub enum TikuProvider {
    Yanxi(yanxi::TikuYanxi),
    Like(like::TikuLike),
    Adapter(adapter::TikuAdapter),
    Ai(ai::TikuAi),
    SiliconFlow(siliconflow::TikuSiliconFlow),
    Fallback(Vec<TikuProvider>),
    Disabled,
}

impl TikuProvider {
    /// 分发查询到具体实现（不带错题反馈）
    pub async fn query(&self, title: &str, q_type: &str, options: &str) -> Option<String> {
        self.query_with_feedback(title, q_type, options, None).await
    }

    /// 分发查询到具体实现（支持章节检测错题反馈）
    pub async fn query_with_feedback(
        &self,
        title: &str,
        q_type: &str,
        options: &str,
        feedback: Option<&[String]>,
    ) -> Option<String> {
        match self {
            Self::Yanxi(t) => t.query(title, q_type, options).await,
            Self::Like(t) => t.query(title, q_type, options).await,
            Self::Adapter(t) => t.query(title, q_type, options).await,
            Self::Ai(t) => t.query_with_feedback(title, q_type, options, feedback).await,
            Self::SiliconFlow(t) => t.query_with_feedback(title, q_type, options, feedback).await,
            Self::Fallback(providers) => {
                for p in providers {
                    if let Some(ans) = Box::pin(p.query_with_feedback(title, q_type, options, feedback)).await {
                        return Some(ans);
                    }
                }
                None
            }
            Self::Disabled => None,
        }
    }

    /// 名称
    pub fn name(&self) -> &str {
        match self {
            Self::Yanxi(t) => t.name(),
            Self::Like(t) => t.name(),
            Self::Adapter(t) => t.name(),
            Self::Ai(t) => t.name(),
            Self::SiliconFlow(t) => t.name(),
            Self::Fallback(_) => "多题库回退",
            Self::Disabled => "已禁用",
        }
    }

    /// 检查连接（仅 AI 类题库需要）
    pub async fn check_connection(&self) -> bool {
        match self {
            Self::Ai(t) => t.check_connection().await,
            Self::SiliconFlow(t) => t.check_connection().await,
            Self::Fallback(providers) => {
                for p in providers {
                    if !Box::pin(p.check_connection()).await {
                        return false;
                    }
                }
                true
            }
            _ => true,
        }
    }

    /// 是否为 AI 大模型题库（含多题库回退中的 AI / SiliconFlow）
    pub fn is_ai_provider(&self) -> bool {
        match self {
            Self::Ai(_) | Self::SiliconFlow(_) => true,
            Self::Fallback(providers) => providers.iter().any(|p| p.is_ai_provider()),
            _ => false,
        }
    }

    /// 初始化（LIKE 知识库需要获取余额）
    pub async fn init(&self) {
        match self {
            Self::Like(like) => like.init().await,
            Self::Fallback(providers) => {
                for p in providers {
                    Box::pin(p.init()).await;
                }
            }
            _ => {}
        }
    }
}

fn build_single_provider(name: &str, config: &AppConfig) -> TikuProvider {
    match name.trim().to_lowercase().as_str() {
        "yanxi" | "tikuyanxi" => TikuProvider::Yanxi(yanxi::TikuYanxi::new(&config.tiku_tokens)),
        "like" | "tikulike" => TikuProvider::Like(like::TikuLike::new(
            &config.tiku_tokens,
            config.like_search,
            config.like_vision,
            &config.like_model,
            config.like_retry,
            config.like_retry_times,
        )),
        "adapter" | "tikuadapter" => {
            TikuProvider::Adapter(adapter::TikuAdapter::new(&config.tiku_adapter_url))
        }
        "ai" => {
            if config.ai_endpoint.trim().is_empty() || config.ai_key.trim().is_empty() {
                tracing::error!(
                    "AI 题库配置不完整 (endpoint={}, key已设置={})，请填写 API 端点和 Key",
                    config.ai_endpoint.trim(),
                    !config.ai_key.trim().is_empty()
                );
                TikuProvider::Disabled
            } else {
                tracing::info!(
                    "启用 AI 大模型题库: endpoint={}, model={}",
                    config.ai_endpoint.trim(),
                    config.ai_model.trim()
                );
                TikuProvider::Ai(ai::TikuAi::new(
                    &config.ai_endpoint,
                    &config.ai_key,
                    &config.ai_model,
                    &config.ai_proxy,
                    config.ai_min_interval,
                    config.ai_retry_times,
                ))
            }
        }
        "siliconflow" => {
            if config.siliconflow_key.trim().is_empty() {
                tracing::error!("SiliconFlow 题库配置不完整，请填写 Key");
                TikuProvider::Disabled
            } else {
                TikuProvider::SiliconFlow(siliconflow::TikuSiliconFlow::new(
                    &config.siliconflow_endpoint,
                    &config.siliconflow_key,
                    &config.siliconflow_model,
                    config.ai_min_interval,
                    config.ai_retry_times,
                ))
            }
        }
        other => {
            tracing::error!("未知题库提供者: {}，已忽略", other);
            TikuProvider::Disabled
        }
    }
}

/// 题库管理器
///
/// 对应 Python Tiku 基类的 query() 方法和配置管理
pub struct TikuManager {
    pub provider: TikuProvider,
    pub cache: cache::CacheDAO,
    pub disabled: bool,
    pub submit: bool,
    pub cover_rate: f64,
    pub true_list: Vec<String>,
    pub false_list: Vec<String>,
    pub delay: f64,
    pub ai_retry_times: u32,
    skip_subsequent_works: AtomicBool,
    is_running: Arc<AtomicBool>,
    is_paused: Arc<AtomicBool>,
}

impl TikuManager {
    /// 从配置创建题库管理器
    ///
    /// 对应 Python Tiku.get_tiku_from_config() + Tiku.init_tiku()
    pub fn from_config(config: &AppConfig) -> Self {
        let provider_name = config.tiku_provider.trim();
        let disabled = provider_name.is_empty();

        let provider = if disabled {
            TikuProvider::Disabled
        } else {
            let names: Vec<&str> = provider_name
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if names.len() <= 1 {
                build_single_provider(provider_name, config)
            } else {
                let providers: Vec<TikuProvider> = names
                    .into_iter()
                    .map(|n| build_single_provider(n, config))
                    .filter(|p| !matches!(p, TikuProvider::Disabled))
                    .collect();
                match providers.len() {
                    0 => TikuProvider::Disabled,
                    1 => providers.into_iter().next().unwrap(),
                    _ => TikuProvider::Fallback(providers),
                }
            }
        };

        let true_list: Vec<String> = config
            .true_list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let false_list: Vec<String> = config
            .false_list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        // 缓存文件优先使用 lib.rs setup 注入的 AppHandle 配置目录，
        // 与 config.json 保持同一数据根；未注入时回退到 LOCALAPPDATA / HOME
        let cache_path = TIKU_CACHE_BASE
            .get()
            .cloned()
            .unwrap_or_else(default_cache_base_dir)
            .join("cache.json");

        Self {
            disabled: disabled || matches!(provider, TikuProvider::Disabled),
            provider,
            cache: cache::CacheDAO::new(cache_path),
            submit: config.tiku_submit,
            cover_rate: config.tiku_cover_rate,
            true_list,
            false_list,
            delay: config.tiku_delay,
            ai_retry_times: config.ai_retry_times,
            skip_subsequent_works: AtomicBool::new(false),
            is_running: Arc::new(AtomicBool::new(true)),
            is_paused: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 绑定任务运行/暂停控制信号（使 AI 重试循环与作业提交可即时响应暂停/取消）
    pub fn with_run_control(
        mut self,
        is_running: Arc<AtomicBool>,
        is_paused: Arc<AtomicBool>,
    ) -> Self {
        self.is_running = is_running;
        self.is_paused = is_paused;
        self
    }

    /// 返回当前运行控制句柄
    pub fn run_control(&self) -> ai::RunControl<'_> {
        ai::RunControl {
            is_running: &self.is_running,
            is_paused: &self.is_paused,
        }
    }

    /// 若任务处于暂停状态则等待恢复；返回 true 表示可继续，false 表示已取消
    pub async fn wait_if_paused(&self) -> bool {
        self.run_control().wait_if_paused().await
    }

    /// 查询题目答案（带缓存 + 答案验证）
    ///
    /// 对应 Python Tiku.query()
    /// 流程：预处理标题 -> 查缓存 -> 查题库 -> 验证答案 -> 缓存
    pub async fn query(&self, q_title: &str, q_type: &str, options: &str) -> QueryResult {
        self.query_with_feedback(q_title, q_type, options, None).await
    }

    /// 查询题目答案（支持章节检测错误反馈；存在反馈时跳过缓存以便大模型参考错因重新作答）
    pub async fn query_with_feedback(
        &self,
        q_title: &str,
        q_type: &str,
        options: &str,
        feedback: Option<&[String]>,
    ) -> QueryResult {
        if self.disabled {
            return QueryResult {
                answer: None,
                source: "disabled".to_string(),
            };
        }

        // 预处理标题：去除开头数字和分数后缀
        let title = preprocess_title(q_title);
        tracing::debug!("原始标题: {} -> 处理后: {}", q_title, title);

        let skip_cache = feedback.is_some_and(|f| !f.is_empty());

        // 先查缓存（重做模式跳过缓存）
        if !skip_cache {
            if let Some(cached) = self.cache.get(&title).await {
                tracing::info!("从缓存中获取答案: {} -> {}", title, cached);
                return QueryResult {
                    answer: Some(cached.trim().to_string()),
                    source: "cache".to_string(),
                };
            }
        }

        // 多题库回退时逐个查询并单独校验，任一子题库类型不符则继续回退下一个
        if let TikuProvider::Fallback(ref providers) = self.provider {
            for provider in providers {
                if let Some(answer) = self
                    .query_single_provider(provider, &title, q_type, options, feedback)
                    .await
                {
                    self.cache.set(&title, &answer).await;
                    return QueryResult {
                        answer: Some(answer),
                        source: "tiku".to_string(),
                    };
                }
            }
            tracing::error!("从多题库回退获取答案失败: {}", title);
            return QueryResult {
                answer: None,
                source: "none".to_string(),
            };
        }

        // 单题库查询
        if let Some(answer) = self
            .query_single_provider(&self.provider, &title, q_type, options, feedback)
            .await
        {
            self.cache.set(&title, &answer).await;
            return QueryResult {
                answer: Some(answer),
                source: "tiku".to_string(),
            };
        } else {
            tracing::error!("从{}获取答案失败: {}", self.provider.name(), title);
        }

        QueryResult {
            answer: None,
            source: "none".to_string(),
        }
    }

    /// 批量查询题目答案（带缓存、答案校验与 AI 整题一起提问）
    ///
    /// 对应 Python Tiku.query_all() + TikuFallback._query_all()
    pub async fn query_all_with_feedback(
        &self,
        questions: &[BatchQuestion<'_>],
        feedback: Option<&[String]>,
    ) -> Vec<QueryResult> {
        if self.disabled {
            return vec![
                QueryResult {
                    answer: None,
                    source: "disabled".to_string(),
                };
                questions.len()
            ];
        }

        let mut results: Vec<QueryResult> = vec![
            QueryResult {
                answer: None,
                source: "none".to_string(),
            };
            questions.len()
        ];

        let skip_cache = feedback.is_some_and(|f| !f.is_empty());
        let mut processed_titles: Vec<String> = Vec::with_capacity(questions.len());
        let mut pending_indices: Vec<usize> = Vec::new();

        for (idx, q) in questions.iter().enumerate() {
            let title = preprocess_title(q.title);
            tracing::debug!("原始标题: {} -> 处理后: {}", q.title, title);
            if !skip_cache {
                if let Some(cached) = self.cache.get(&title).await {
                    tracing::info!("从缓存中获取答案: {} -> {}", title, cached);
                    results[idx] = QueryResult {
                        answer: Some(cached.trim().to_string()),
                        source: "cache".to_string(),
                    };
                    processed_titles.push(title);
                    continue;
                }
            }
            processed_titles.push(title);
            pending_indices.push(idx);
        }

        if pending_indices.is_empty() {
            return results;
        }

        let remaining = self
            .query_provider_batch(
                &self.provider,
                questions,
                &processed_titles,
                pending_indices,
                feedback,
                &mut results,
            )
            .await;

        for idx in remaining {
            tracing::error!(
                "从{}获取答案失败: {}",
                self.provider.name(),
                processed_titles[idx]
            );
        }

        results
    }

    /// 按子题库执行批量查询，返回仍未命中的题目索引列表
    fn query_provider_batch<'a>(
        &'a self,
        provider: &'a TikuProvider,
        questions: &'a [BatchQuestion<'_>],
        processed_titles: &'a [String],
        pending_indices: Vec<usize>,
        feedback: Option<&'a [String]>,
        results: &'a mut [QueryResult],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<usize>> + Send + 'a>> {
        Box::pin(async move {
            if pending_indices.is_empty() {
                return pending_indices;
            }

            match provider {
                TikuProvider::Fallback(providers) => {
                    let mut pending = pending_indices;
                    for sub in providers {
                        if pending.is_empty() {
                            break;
                        }
                        pending = self
                            .query_provider_batch(
                                sub,
                                questions,
                                processed_titles,
                                pending,
                                feedback,
                                results,
                            )
                            .await;
                    }
                    pending
                }
                TikuProvider::Ai(t) => {
                    let sub_questions: Vec<BatchQuestion<'_>> = pending_indices
                        .iter()
                        .map(|&idx| BatchQuestion {
                            title: processed_titles[idx].as_str(),
                            q_type: questions[idx].q_type,
                            options: questions[idx].options,
                        })
                        .collect();
                    let true_list = &self.true_list;
                    let false_list = &self.false_list;
                    let answers = t
                        .query_batch_with_feedback_checked_with_control(
                            &sub_questions,
                            feedback,
                            Some(self.run_control()),
                            |pos, ans| {
                                answer_check::check_answer_with_options(
                                    ans,
                                    sub_questions[pos].q_type,
                                    sub_questions[pos].options,
                                    true_list,
                                    false_list,
                                )
                            },
                        )
                        .await;

                    let mut next_pending = Vec::new();
                    for (orig_idx, ans_opt) in pending_indices.into_iter().zip(answers.into_iter())
                    {
                        if let Some(ans) = ans_opt {
                            tracing::info!(
                                "从{}获取答案: {} -> {}",
                                provider.name(),
                                processed_titles[orig_idx],
                                ans
                            );
                            self.cache.set(&processed_titles[orig_idx], &ans).await;
                            results[orig_idx] = QueryResult {
                                answer: Some(ans),
                                source: "tiku".to_string(),
                            };
                        } else {
                            next_pending.push(orig_idx);
                        }
                    }
                    next_pending
                }
                TikuProvider::SiliconFlow(t) => {
                    let sub_questions: Vec<BatchQuestion<'_>> = pending_indices
                        .iter()
                        .map(|&idx| BatchQuestion {
                            title: processed_titles[idx].as_str(),
                            q_type: questions[idx].q_type,
                            options: questions[idx].options,
                        })
                        .collect();
                    let true_list = &self.true_list;
                    let false_list = &self.false_list;
                    let answers = t
                        .query_batch_with_feedback_checked_with_control(
                            &sub_questions,
                            feedback,
                            Some(self.run_control()),
                            |pos, ans| {
                                answer_check::check_answer_with_options(
                                    ans,
                                    sub_questions[pos].q_type,
                                    sub_questions[pos].options,
                                    true_list,
                                    false_list,
                                )
                            },
                        )
                        .await;

                    let mut next_pending = Vec::new();
                    for (orig_idx, ans_opt) in pending_indices.into_iter().zip(answers.into_iter())
                    {
                        if let Some(ans) = ans_opt {
                            tracing::info!(
                                "从{}获取答案: {} -> {}",
                                provider.name(),
                                processed_titles[orig_idx],
                                ans
                            );
                            self.cache.set(&processed_titles[orig_idx], &ans).await;
                            results[orig_idx] = QueryResult {
                                answer: Some(ans),
                                source: "tiku".to_string(),
                            };
                        } else {
                            next_pending.push(orig_idx);
                        }
                    }
                    next_pending
                }
                TikuProvider::Disabled => pending_indices,
                _ => {
                    let mut next_pending = Vec::new();
                    for orig_idx in pending_indices {
                        if !self.wait_if_paused().await {
                            next_pending.push(orig_idx);
                            continue;
                        }
                        if self.delay > 0.0 {
                            tokio::time::sleep(std::time::Duration::from_secs_f64(self.delay))
                                .await;
                        }
                        let q = &questions[orig_idx];
                        tracing::info!(
                            "正在查询: {} [{}]",
                            processed_titles[orig_idx],
                            q.q_type
                        );
                        if let Some(ans) = self
                            .query_single_provider(
                                provider,
                                &processed_titles[orig_idx],
                                q.q_type,
                                q.options,
                                feedback,
                            )
                            .await
                        {
                            self.cache.set(&processed_titles[orig_idx], &ans).await;
                            results[orig_idx] = QueryResult {
                                answer: Some(ans),
                                source: "tiku".to_string(),
                            };
                        } else {
                            next_pending.push(orig_idx);
                        }
                    }
                    next_pending
                }
            }
        })
    }

    /// 查询单个子题库并校验答案类型（AI/SiliconFlow 校验失败也会纳入重试预算）
    async fn query_single_provider(
        &self,
        provider: &TikuProvider,
        title: &str,
        q_type: &str,
        options: &str,
        feedback: Option<&[String]>,
    ) -> Option<String> {
        let true_list = &self.true_list;
        let false_list = &self.false_list;

        match provider {
            TikuProvider::Ai(t) => {
                let ans = t
                    .query_with_feedback_checked(title, q_type, options, feedback, |a| {
                        answer_check::check_answer_with_options(
                            a, q_type, options, true_list, false_list,
                        )
                    })
                    .await?;
                tracing::info!("从{}获取答案: {} -> {}", provider.name(), title, ans);
                Some(ans)
            }
            TikuProvider::SiliconFlow(t) => {
                let ans = t
                    .query_with_feedback_checked(title, q_type, options, feedback, |a| {
                        answer_check::check_answer_with_options(
                            a, q_type, options, true_list, false_list,
                        )
                    })
                    .await?;
                tracing::info!("从{}获取答案: {} -> {}", provider.name(), title, ans);
                Some(ans)
            }
            _ => {
                let raw = provider
                    .query_with_feedback(title, q_type, options, feedback)
                    .await?;
                let answer = raw.trim().to_string();
                tracing::info!("从{}获取答案: {} -> {}", provider.name(), title, answer);
                if answer_check::check_answer_with_options(
                    &answer, q_type, options, true_list, false_list,
                ) {
                    Some(answer)
                } else {
                    tracing::info!(
                        "从{}获取到的答案类型与题目类型不符，已舍弃",
                        provider.name()
                    );
                    None
                }
            }
        }
    }

    /// 判断题答案选择
    ///
    /// 对应 Python Tiku.judgement_select()
    /// 将获取到的答案与内置词表及 true_list / false_list 比对，返回布尔值
    pub fn judgement_select(&self, answer: &str) -> bool {
        match answer_check::check_judgement(answer, &self.true_list, &self.false_list) {
            1 => true,
            0 => false,
            _ => {
                // 无法判断，随机选择
                tracing::error!(
                    "无法判断答案 -> {} 对应的是正确还是错误，本次将随机选择",
                    answer
                );
                rand::random()
            }
        }
    }

    /// 获取提交参数
    ///
    /// 对应 Python Tiku.get_submit_params()
    /// 留空直接提交，"1" 保存但不提交
    pub fn get_submit_flag(&self) -> &str {
        if self.submit {
            ""
        } else {
            "1"
        }
    }

    /// 检查 LLM 连接
    pub async fn check_connection(&self) -> bool {
        self.provider.check_connection().await
    }

    /// 当前题库是否为 AI 大模型题库
    pub fn is_ai_provider(&self) -> bool {
        self.provider.is_ai_provider()
    }

    /// AI 大模型重试次数配置（不含首次请求）
    pub fn ai_retry_times(&self) -> u32 {
        self.ai_retry_times
    }

    /// 标记本次运行后续所有作业任务均跳过（AI 重试全部失败后触发）
    pub fn mark_skip_subsequent_works(&self) {
        self.skip_subsequent_works.store(true, Ordering::SeqCst);
    }

    /// 是否已触发跳过后续作业任务的熔断标记
    pub fn should_skip_subsequent_works(&self) -> bool {
        self.skip_subsequent_works.load(Ordering::SeqCst)
    }

    /// 初始化（LIKE 知识库需要获取余额）
    pub async fn init(&self) {
        self.provider.init().await;
    }
}

/// 预处理题目标题
///
/// 对应 Python Tiku.query() 中的预处理逻辑：
/// 1. 去除开头的数字序号
/// 2. 去除结尾的分数标记（如 "（1.0分）"）
fn preprocess_title(title: &str) -> String {
    let t = re_num_prefix().replace(title, "").to_string();
    re_score_suffix().replace(&t, "").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_preprocess_title_removes_number_prefix() {
        assert_eq!(preprocess_title("1以下哪个是正确的"), "以下哪个是正确的");
        assert_eq!(preprocess_title("23题目内容"), "题目内容");
        assert_eq!(preprocess_title("100多选题"), "多选题");
    }

    #[test]
    fn test_is_ai_provider_detection() {
        let ai_cfg = AppConfig {
            tiku_provider: "AI".to_string(),
            ai_endpoint: "https://example.com/v1".to_string(),
            ai_key: "sk-test".to_string(),
            ..Default::default()
        };
        assert!(TikuManager::from_config(&ai_cfg).is_ai_provider());

        let sf_cfg = AppConfig {
            tiku_provider: "SiliconFlow".to_string(),
            siliconflow_key: "sk-sf".to_string(),
            ..Default::default()
        };
        assert!(TikuManager::from_config(&sf_cfg).is_ai_provider());

        let fallback_cfg = AppConfig {
            tiku_provider: "TikuYanxi,AI".to_string(),
            tiku_tokens: "tok".to_string(),
            ai_endpoint: "https://example.com/v1".to_string(),
            ai_key: "sk-test".to_string(),
            ..Default::default()
        };
        assert!(TikuManager::from_config(&fallback_cfg).is_ai_provider());

        let yanxi_cfg = AppConfig {
            tiku_provider: "TikuYanxi".to_string(),
            tiku_tokens: "tok".to_string(),
            ..Default::default()
        };
        assert!(!TikuManager::from_config(&yanxi_cfg).is_ai_provider());
        assert!(!TikuManager::from_config(&AppConfig::default()).is_ai_provider());
    }

    #[test]
    fn test_preprocess_title_removes_score_suffix() {
        assert_eq!(
            preprocess_title("题目内容\u{ff08}1.0\u{5206}\u{ff09}"),
            "题目内容"
        );
        assert_eq!(
            preprocess_title("题目\u{ff08}2.5\u{5206}\u{ff09}"),
            "题目"
        );
    }

    #[test]
    fn test_preprocess_title_removes_both() {
        assert_eq!(
            preprocess_title("1题目内容\u{ff08}1.0\u{5206}\u{ff09}"),
            "题目内容"
        );
    }

    #[test]
    fn test_preprocess_title_no_change() {
        assert_eq!(preprocess_title("普通题目"), "普通题目");
    }

    #[test]
    fn test_from_config_disabled() {
        let config = AppConfig::default();
        let manager = TikuManager::from_config(&config);
        assert!(manager.disabled);
        assert!(matches!(manager.provider, TikuProvider::Disabled));
    }

    #[test]
    fn test_judgement_select_true() {
        let config = AppConfig::default();
        let manager = TikuManager::from_config(&config);
        assert!(manager.judgement_select("正确"));
        assert!(manager.judgement_select("对"));
    }

    #[test]
    fn test_judgement_select_false() {
        let config = AppConfig::default();
        let manager = TikuManager::from_config(&config);
        assert!(!manager.judgement_select("错误"));
        assert!(!manager.judgement_select("错"));
    }

    #[test]
    fn test_get_submit_flag() {
        let mut config = AppConfig::default();

        config.tiku_submit = true;
        let manager = TikuManager::from_config(&config);
        assert_eq!(manager.get_submit_flag(), "");

        config.tiku_submit = false;
        let manager2 = TikuManager::from_config(&config);
        assert_eq!(manager2.get_submit_flag(), "1");
    }

    #[test]
    fn test_ai_retry_times_and_skip_subsequent_works_flag() {
        let config = AppConfig {
            tiku_provider: "AI".to_string(),
            ai_endpoint: "https://example.com/v1".to_string(),
            ai_key: "sk-test".to_string(),
            ai_retry_times: 5,
            ..Default::default()
        };
        let manager = TikuManager::from_config(&config);
        assert_eq!(manager.ai_retry_times(), 5);
        assert!(!manager.should_skip_subsequent_works());
        manager.mark_skip_subsequent_works();
        assert!(manager.should_skip_subsequent_works());

        // 新的任务运行创建新实例时自动恢复
        let fresh_manager = TikuManager::from_config(&config);
        assert!(!fresh_manager.should_skip_subsequent_works());
    }

    #[test]
    fn test_app_config_ignores_legacy_ai_batch_size() {
        let json = r#"{"tikuProvider":"AI","aiEndpoint":"https://example.com/v1","aiKey":"sk-test","aiBatchSize":5}"#;
        let config: AppConfig = serde_json::from_str(json).expect("should ignore legacy aiBatchSize");
        let manager = TikuManager::from_config(&config);
        assert!(manager.is_ai_provider());
    }
}
