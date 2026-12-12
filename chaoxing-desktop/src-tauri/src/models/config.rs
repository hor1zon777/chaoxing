use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default = "default_jobs")]
    pub jobs: u32,
    /// 单门课程内同时并行处理的任务点数（章节内并发度）
    #[serde(default = "default_tasks_per_chapter")]
    pub tasks_per_chapter: u32,
    /// 单门课程内同时并行处理的章节数（章节级并发度，>1 时打破顺序解锁约束）
    #[serde(default = "default_chapters_per_course")]
    pub chapters_per_course: u32,
    #[serde(default = "default_notopen_action")]
    pub notopen_action: String,
    /// 任务失败/未开启章节的重试等待时间（秒，默认 1.0）
    #[serde(default = "default_retry_interval")]
    pub retry_interval: f64,
    /// 是否在刷课开始时自动完成进行中的签到（默认 false）
    #[serde(default)]
    pub auto_sign: bool,
    /// 是否允许章节检测答错后自动重做（默认 false）
    #[serde(default)]
    pub work_redo_enabled: bool,
    /// 章节检测答错后的最大重做次数（默认 3）
    #[serde(default = "default_work_max_retries")]
    pub work_max_retries: u32,
    /// 是否在刷完课程任务点后增加章节学习次数（默认 false）
    #[serde(default)]
    pub add_learning_count: bool,
    /// 章节学习次数的目标总次数（默认 100）
    #[serde(default = "default_target_count")]
    pub target_count: u32,
    // 题库
    #[serde(default)]
    pub tiku_provider: String,
    #[serde(default)]
    pub tiku_tokens: String,
    #[serde(default)]
    pub tiku_submit: bool,
    #[serde(default = "default_cover_rate")]
    pub tiku_cover_rate: f64,
    #[serde(default = "default_delay")]
    pub tiku_delay: f64,
    // AI
    #[serde(default)]
    pub ai_endpoint: String,
    #[serde(default)]
    pub ai_key: String,
    #[serde(default)]
    pub ai_model: String,
    #[serde(default)]
    pub ai_proxy: String,
    #[serde(default = "default_ai_interval")]
    pub ai_min_interval: u32,
    /// AI 大模型未返回答案时的重试次数（不含首次请求，默认 3，0 表示不重试）
    #[serde(default = "default_ai_retry_times")]
    pub ai_retry_times: u32,
    /// AI 单次合并提问的小题数量（单选/多选/判断/填空合并，默认 5，1 表示逐题提问）
    #[serde(default = "default_ai_batch_size")]
    pub ai_batch_size: u32,
    // SiliconFlow
    #[serde(default)]
    pub siliconflow_key: String,
    #[serde(default = "default_sf_model")]
    pub siliconflow_model: String,
    #[serde(default = "default_sf_endpoint")]
    pub siliconflow_endpoint: String,
    // LIKE
    #[serde(default)]
    pub like_search: bool,
    #[serde(default = "default_true")]
    pub like_vision: bool,
    #[serde(default = "default_like_model")]
    pub like_model: String,
    #[serde(default = "default_true")]
    pub like_retry: bool,
    #[serde(default = "default_retry_times")]
    pub like_retry_times: u32,
    // Adapter
    #[serde(default)]
    pub tiku_adapter_url: String,
    // 判断题
    #[serde(default = "default_true_list")]
    pub true_list: String,
    #[serde(default = "default_false_list")]
    pub false_list: String,
    // 通知
    #[serde(default)]
    pub notification_provider: String,
    #[serde(default)]
    pub notification_url: String,
    #[serde(default)]
    pub notification_tg_chat_id: String,
    // LLM 检查
    #[serde(default = "default_true")]
    pub check_llm_connection: bool,
}

fn default_speed() -> f64 {
    1.0
}
fn default_jobs() -> u32 {
    4
}
fn default_tasks_per_chapter() -> u32 {
    1
}
fn default_chapters_per_course() -> u32 {
    1
}
fn default_notopen_action() -> String {
    "retry".to_string()
}
fn default_retry_interval() -> f64 {
    1.0
}
fn default_work_max_retries() -> u32 {
    3
}
fn default_target_count() -> u32 {
    100
}
fn default_cover_rate() -> f64 {
    0.9
}
fn default_delay() -> f64 {
    1.0
}
fn default_ai_interval() -> u32 {
    3
}
fn default_ai_retry_times() -> u32 {
    3
}
fn default_ai_batch_size() -> u32 {
    5
}
fn default_sf_model() -> String {
    "deepseek-ai/DeepSeek-R1".to_string()
}
fn default_sf_endpoint() -> String {
    "https://api.siliconflow.cn/v1/chat/completions".to_string()
}
fn default_like_model() -> String {
    "glm-4.5-air".to_string()
}
fn default_retry_times() -> u32 {
    3
}
fn default_true_list() -> String {
    "正确,对,√,是".to_string()
}
fn default_false_list() -> String {
    "错误,错,×,否,不对,不正确".to_string()
}
fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            speed: default_speed(),
            jobs: default_jobs(),
            tasks_per_chapter: default_tasks_per_chapter(),
            chapters_per_course: default_chapters_per_course(),
            notopen_action: default_notopen_action(),
            retry_interval: default_retry_interval(),
            auto_sign: false,
            work_redo_enabled: false,
            work_max_retries: default_work_max_retries(),
            add_learning_count: false,
            target_count: default_target_count(),
            tiku_provider: String::new(),
            tiku_tokens: String::new(),
            tiku_submit: false,
            tiku_cover_rate: default_cover_rate(),
            tiku_delay: default_delay(),
            ai_endpoint: String::new(),
            ai_key: String::new(),
            ai_model: String::new(),
            ai_proxy: String::new(),
            ai_min_interval: default_ai_interval(),
            ai_retry_times: default_ai_retry_times(),
            ai_batch_size: default_ai_batch_size(),
            siliconflow_key: String::new(),
            siliconflow_model: default_sf_model(),
            siliconflow_endpoint: default_sf_endpoint(),
            like_search: false,
            like_vision: default_true(),
            like_model: default_like_model(),
            like_retry: default_true(),
            like_retry_times: default_retry_times(),
            tiku_adapter_url: String::new(),
            true_list: default_true_list(),
            false_list: default_false_list(),
            notification_provider: String::new(),
            notification_url: String::new(),
            notification_tg_chat_id: String::new(),
            check_llm_connection: default_true(),
        }
    }
}
