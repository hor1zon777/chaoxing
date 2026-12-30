//! AI 大模型答题（OpenAI 兼容接口）
//!
//! 对应 Python AI 类
//! 使用 reqwest 直接调用 OpenAI 兼容 API
//! 支持代理、请求间隔控制

use regex::Regex;
use reqwest::Client;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;
use tokio::sync::Mutex;
use tracing;

/// 批量查询输入题目引用
#[derive(Debug, Clone, Copy)]
pub struct BatchQuestion<'a> {
    pub title: &'a str,
    pub q_type: &'a str,
    pub options: &'a str,
}

/// 运行控制信号（用于在 AI 重试间隙及时响应暂停/取消）
#[derive(Clone, Copy)]
pub struct RunControl<'a> {
    pub is_running: &'a std::sync::atomic::AtomicBool,
    pub is_paused: &'a std::sync::atomic::AtomicBool,
}

impl<'a> RunControl<'a> {
    /// 若已暂停则等待恢复；返回 true 表示可继续执行，false 表示已取消
    pub async fn wait_if_paused(&self) -> bool {
        use std::sync::atomic::Ordering;
        if !self.is_running.load(Ordering::SeqCst) {
            return false;
        }
        while self.is_paused.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            if !self.is_running.load(Ordering::SeqCst) {
                return false;
            }
        }
        true
    }
}

pub(crate) fn preview_rejected_answer(answer: &str) -> String {
    let single_line = answer.replace('\r', "\\r").replace('\n', "\\n");
    let mut chars = single_line.chars();
    let preview: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() {
        format!("{}...", preview)
    } else {
        preview
    }
}

pub(crate) const AI_BATCH_SYSTEM_PROMPT: &str = "请根据以下整道作业/测验中的全部题目依次作答，每道题均标明了题号(id)与题型，规则如下：\n\
- 单选题：仅选择1个正确选项，输出该选项的具体内容（不要包含A/B/C/D字母前缀）\n\
- 多选题：选择所有正确选项（通常两个或以上），输出各选项的具体内容（不要包含A/B/C/D字母前缀）\n\
- 判断题：只能回答\"正确\"或\"错误\"\n\
- 填空题：直接给出填空内容\n\
- 简答题：根据语境和相关知识直接给出准确完整的答案\n\
请严格以JSON格式一次性输出所有题目的答案，示例回答：{\"Answers\": [{\"id\": 1, \"Answer\": [\"正确选项内容\"]}, {\"id\": 2, \"Answer\": [\"选项1\", \"选项2\"]}, {\"id\": 3, \"Answer\": [\"正确\"]}, {\"id\": 4, \"Answer\": [\"填空或简答内容\"]}]}。\
请确保包含全部题号且不要遗漏，除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料";

/// Markdown JSON 包装清理正则
static MD_JSON_RE: OnceLock<Regex> = OnceLock::new();
/// 选项字母前缀清理正则
static OPTION_LETTER_RE: OnceLock<Regex> = OnceLock::new();
/// 题号数字提取正则
static ITEM_ID_RE: OnceLock<Regex> = OnceLock::new();

fn md_json_re() -> &'static Regex {
    MD_JSON_RE.get_or_init(|| Regex::new(r"(?s)^\s*```(?:json)?\s*(.*?)\s*```\s*$").unwrap())
}

fn option_letter_re() -> &'static Regex {
    OPTION_LETTER_RE.get_or_init(|| Regex::new(r"^[A-Z]\s*").unwrap())
}

fn item_id_re() -> &'static Regex {
    ITEM_ID_RE.get_or_init(|| Regex::new(r"\d+").unwrap())
}

pub(crate) fn clean_ai_options(options: &str) -> String {
    let re = option_letter_re();
    options
        .split('\n')
        .map(|o| re.replace(o, "").to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_batch_question_block(item_id: usize, q: &BatchQuestion<'_>) -> String {
    let label = match q.q_type {
        "single" => "单选题",
        "multiple" => "多选题",
        "judgement" => "判断题",
        "completion" => "填空题",
        "shortanswer" => "简答题",
        _ => "简答题",
    };
    if q.q_type == "single" || q.q_type == "multiple" {
        let cleaned = clean_ai_options(q.options);
        format!("【第{}题】({})\n题目：{}\n选项：\n{}", item_id, label, q.title, cleaned)
    } else {
        format!("【第{}题】({})\n题目：{}", item_id, label, q.title)
    }
}

pub(crate) fn build_batch_user_content(questions: &[BatchQuestion<'_>]) -> String {
    let blocks: Vec<String> = questions
        .iter()
        .enumerate()
        .map(|(idx, q)| format_batch_question_block(idx + 1, q))
        .collect();
    format!(
        "以下为整道作业/测验的全部 {} 道题目，请一次性依次作答：\n\n{}",
        questions.len(),
        blocks.join("\n\n")
    )
}

fn normalize_batch_answer_value(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(if *b { "正确" } else { "错误" }.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        serde_json::Value::Array(arr) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|elem| match elem {
                    serde_json::Value::Bool(b) => {
                        Some(if *b { "正确" } else { "错误" }.to_string())
                    }
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    serde_json::Value::String(s) => {
                        let t = s.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_string())
                        }
                    }
                    _ => None,
                })
                .collect();
            let joined = parts.join("\n").trim().to_string();
            if joined.is_empty() {
                None
            } else {
                Some(joined)
            }
        }
        serde_json::Value::Object(_) => None,
    }
}

fn parse_batch_item_id(val: &serde_json::Value) -> Option<usize> {
    match val {
        serde_json::Value::Number(n) => n.as_u64().and_then(|u| usize::try_from(u).ok()),
        serde_json::Value::String(s) => item_id_re()
            .find(s)
            .and_then(|m| m.as_str().parse::<usize>().ok()),
        _ => None,
    }
}

fn parse_json_lenient(content: &str) -> Result<serde_json::Value, serde_json::Error> {
    let cleaned = remove_md_json_wrapper(content);
    match serde_json::from_str::<serde_json::Value>(&cleaned) {
        Ok(v) => Ok(v),
        Err(first_err) => {
            for (open_ch, close_ch) in [('{', '}'), ('[', ']')] {
                if let (Some(start), Some(end)) = (cleaned.find(open_ch), cleaned.rfind(close_ch)) {
                    if end > start {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&cleaned[start..=end]) {
                            return Ok(v);
                        }
                    }
                }
            }
            Err(first_err)
        }
    }
}

/// 解析批量 AI 响应，返回 {1-based id: 答案字符串}
///
/// 若整体 JSON 结构无效则返回 None（便于调用方整批重试）。
/// 解析失败只记录异常和字符长度，不记录模型原文。
pub(crate) fn parse_batch_ai_response(
    content: &str,
    expected_count: usize,
) -> Option<HashMap<usize, String>> {
    let data = match parse_json_lenient(content) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                "无法解析大模型批量输出内容: {}; 待解析文本长度 {} 字符",
                e,
                content.chars().count()
            );
            return None;
        }
    };

    let items: &[serde_json::Value] = match &data {
        serde_json::Value::Object(map) => {
            let found = ["Answers", "answers", "Results", "results", "data"]
                .iter()
                .find_map(|k| map.get(*k).and_then(|v| v.as_array()));
            if let Some(arr) = found {
                arr.as_slice()
            } else {
                // 兼容仅含 1 题时返回 {"Answer": ["答案"]} / {"answer": "答案"}
                if expected_count == 1 {
                    for key in ["Answer", "answer"] {
                        if let Some(v) = map.get(key) {
                            if let Some(ans) = normalize_batch_answer_value(v) {
                                let mut single_map = HashMap::new();
                                single_map.insert(1, ans);
                                return Some(single_map);
                            }
                        }
                    }
                }
                // 兼容 {"1": ["答案"], "2": ["正确"]} 映射格式
                let mut mapped = HashMap::new();
                for (k, v) in map {
                    if let Some(id) = item_id_re()
                        .find(k)
                        .and_then(|m| m.as_str().parse::<usize>().ok())
                    {
                        if id >= 1 && id <= expected_count {
                            if let Some(ans) = normalize_batch_answer_value(v) {
                                mapped.insert(id, ans);
                            }
                        }
                    }
                }
                if !mapped.is_empty() {
                    return Some(mapped);
                }
                tracing::error!(
                    "无法解析大模型批量输出内容: 缺少 Answers 字段; 待解析文本长度 {} 字符",
                    content.chars().count()
                );
                return None;
            }
        }
        serde_json::Value::Array(arr) => arr.as_slice(),
        _ => {
            tracing::error!(
                "无法解析大模型批量输出内容: 顶层类型异常; 待解析文本长度 {} 字符",
                content.chars().count()
            );
            return None;
        }
    };

    let mut parsed: HashMap<usize, String> = HashMap::new();
    let mut positional_fallback: Vec<Option<String>> = Vec::new();
    let mut has_any_id = false;

    for entry in items {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let raw_id = ["id", "Id", "ID", "index", "no"]
            .iter()
            .find_map(|k| obj.get(*k));
        let raw_ans = ["Answer", "answer", "Answers", "answers"]
            .iter()
            .find_map(|k| obj.get(*k));
        let ans = raw_ans.and_then(normalize_batch_answer_value);
        if let Some(id) = raw_id.and_then(parse_batch_item_id) {
            has_any_id = true;
            if id >= 1 && id <= expected_count {
                if let Some(a) = ans {
                    parsed.insert(id, a);
                }
            }
        } else {
            positional_fallback.push(ans);
        }
    }

    if !has_any_id && positional_fallback.len() == expected_count {
        for (idx, ans) in positional_fallback.into_iter().enumerate() {
            if let Some(a) = ans {
                parsed.insert(idx + 1, a);
            }
        }
    } else if expected_count == 1
        && parsed.is_empty()
        && !items.is_empty()
        && items.iter().all(|e| !e.is_object())
    {
        if let Some(ans) = normalize_batch_answer_value(&serde_json::Value::Array(items.to_vec())) {
            parsed.insert(1, ans);
        }
    }

    Some(parsed)
}

/// AI 大模型答题
pub struct TikuAi {
    endpoint: String,
    key: String,
    model: String,
    proxy: String,
    min_interval_secs: u32,
    retry_times: u32,
    last_request_time: Mutex<Option<Instant>>,
    client: Client,
}

impl TikuAi {
    /// 从配置创建
    pub fn new(
        endpoint: &str,
        key: &str,
        model: &str,
        proxy: &str,
        min_interval: u32,
        retry_times: u32,
    ) -> Self {
        let client = if !proxy.is_empty() {
            match reqwest::Proxy::all(proxy) {
                Ok(p) => Client::builder()
                    .proxy(p)
                    .timeout(std::time::Duration::from_secs(180))
                    .build()
                    .unwrap_or_else(|e| {
                        tracing::error!("创建带代理的 AI HTTP 客户端失败: {}，回退为无代理", e);
                        Client::builder()
                            .timeout(std::time::Duration::from_secs(180))
                            .build()
                            .unwrap_or_default()
                    }),
                Err(e) => {
                    tracing::error!("AI 代理配置无效: {}，回退为无代理", e);
                    Client::builder()
                        .timeout(std::time::Duration::from_secs(180))
                        .build()
                        .unwrap_or_default()
                }
            }
        } else {
            Client::builder()
                .timeout(std::time::Duration::from_secs(180))
                .build()
                .unwrap_or_default()
        };

        Self {
            endpoint: endpoint.to_string(),
            key: key.to_string(),
            model: model.to_string(),
            proxy: proxy.to_string(),
            min_interval_secs: min_interval,
            retry_times,
            last_request_time: Mutex::new(None),
            client,
        }
    }

    /// 配置的重试次数（不含首次请求）
    pub fn retry_times(&self) -> u32 {
        self.retry_times
    }

    /// 查询题目答案
    ///
    /// 对应 Python AI._query()
    /// 根据题目类型构造不同的 system prompt，解析 JSON 输出
    pub async fn query(&self, title: &str, q_type: &str, options: &str) -> Option<String> {
        self.query_with_feedback(title, q_type, options, None).await
    }

    /// 查询题目答案（支持注入上一轮章节检测的错题反馈）
    pub async fn query_with_feedback(
        &self,
        title: &str,
        q_type: &str,
        options: &str,
        feedback: Option<&[String]>,
    ) -> Option<String> {
        self.query_with_feedback_checked(title, q_type, options, feedback, |_| true)
            .await
    }

    /// 查询题目答案（支持错题反馈与答案校验，未返回有效答案时按 retry_times 重试）
    pub async fn query_with_feedback_checked<F>(
        &self,
        title: &str,
        q_type: &str,
        options: &str,
        feedback: Option<&[String]>,
        mut validate: F,
    ) -> Option<String>
    where
        F: FnMut(&str) -> bool,
    {
        // 去除选项字母前缀，防止大模型直接输出字母而非内容
        let options_text = clean_ai_options(options);

        // 根据题目类型构造 system prompt（与 Python 完全一致）
        let system_prompt = match q_type {
            "single" => {
                "本题为单选题，你只能选择一个选项，请根据题目和选项回答问题，以json格式输出正确的选项内容，示例回答：{\"Answer\": [\"答案\"]}。除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料"
            }
            "multiple" => {
                "本题为多选题，你必须选择两个或以上选项，请根据题目和选项回答问题，以json格式输出正确的选项内容，示例回答：{\"Answer\": [\"答案1\",\n\"答案2\",\n\"答案3\"]}。除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料"
            }
            "completion" => {
                "本题为填空题，你必须根据语境和相关知识填入合适的内容，请根据题目回答问题，以json格式输出正确的答案，示例回答：{\"Answer\": [\"答案\"]}。除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料"
            }
            "judgement" => {
                "本题为判断题，你只能回答正确或者错误，请根据题目回答问题，以json格式输出正确的答案，示例回答：{\"Answer\": [\"正确\"]}。除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料"
            }
            _ => {
                "本题为简答题，你必须根据语境和相关知识填入合适的内容，请根据题目回答问题，以json格式输出正确的答案，示例回答：{\"Answer\": [\"这是我的答案\"]}。除此之外不要输出任何多余的内容，也不要使用MD语法。如果你使用了互联网搜索，也请不要返回搜索的结果和参考资料"
            }
        };

        // 构造用户消息
        let user_content = if q_type == "single" || q_type == "multiple" {
            format!("题目：{}\n选项：{}", title, options_text)
        } else {
            format!("题目：{}", title)
        };

        let mut messages = vec![serde_json::json!({ "role": "system", "content": system_prompt })];
        if let Some(fb_text) = build_work_feedback_text(feedback) {
            messages.push(serde_json::json!({ "role": "system", "content": fb_text }));
        }
        messages.push(serde_json::json!({ "role": "user", "content": user_content }));

        for attempt in 0..=self.retry_times {
            if attempt > 0 {
                tracing::warn!(
                    "AI 大模型未返回有效答案，正在进行第 {}/{} 次重试: {}",
                    attempt,
                    self.retry_times,
                    title
                );
            }

            if let Some(content) = self.request_once(&messages).await {
                if let Some(raw) = self.parse_ai_response(&content) {
                    let answer = raw.trim().to_string();
                    if !answer.is_empty() && validate(&answer) {
                        return Some(answer);
                    }
                    tracing::warn!(
                        "AI 大模型返回的答案类型与题目类型不符，已舍弃: {}",
                        title
                    );
                }
            }
        }

        None
    }

    /// 整题查询题目答案（将整份作业/测验的所有题目合并为一次请求，不拆分小题，失败时整批重试）
    pub async fn query_batch_with_feedback_checked<F>(
        &self,
        questions: &[BatchQuestion<'_>],
        feedback: Option<&[String]>,
        validate: F,
    ) -> Vec<Option<String>>
    where
        F: FnMut(usize, &str) -> bool,
    {
        self.query_batch_with_feedback_checked_with_control(questions, feedback, None, validate)
            .await
    }

    /// 整题查询题目答案（支持响应任务暂停/取消信号）
    pub async fn query_batch_with_feedback_checked_with_control<F>(
        &self,
        questions: &[BatchQuestion<'_>],
        feedback: Option<&[String]>,
        run_control: Option<RunControl<'_>>,
        mut validate: F,
    ) -> Vec<Option<String>>
    where
        F: FnMut(usize, &str) -> bool,
    {
        let mut results: Vec<Option<String>> = vec![None; questions.len()];
        if questions.is_empty() {
            return results;
        }

        tracing::info!("AI 大模型正在整题提问，共 {} 道题目", questions.len());

        let mut pending: Vec<usize> = (0..questions.len()).collect();
        for attempt in 0..=self.retry_times {
            if pending.is_empty() {
                break;
            }
            if let Some(ctrl) = run_control {
                if !ctrl.wait_if_paused().await {
                    tracing::info!("任务已取消，中止 AI 大模型整题查询/重试");
                    break;
                }
            }

            if attempt > 0 {
                tracing::warn!(
                    "AI 大模型整题提问尚有 {} 道题目未返回有效答案，正在进行第 {}/{} 次重试",
                    pending.len(),
                    attempt,
                    self.retry_times
                );
            }

            let sub_questions: Vec<BatchQuestion<'_>> =
                pending.iter().map(|&idx| questions[idx]).collect();
            let mut messages =
                vec![serde_json::json!({ "role": "system", "content": AI_BATCH_SYSTEM_PROMPT })];
            if let Some(fb_text) = build_work_feedback_text(feedback) {
                messages.push(serde_json::json!({ "role": "system", "content": fb_text }));
            }
            messages.push(serde_json::json!({
                "role": "user",
                "content": build_batch_user_content(&sub_questions),
            }));

            let Some(content) = self.request_once(&messages).await else {
                continue;
            };

            let Some(parsed_map) = parse_batch_ai_response(&content, sub_questions.len()) else {
                continue;
            };

            let mut next_pending: Vec<usize> = Vec::new();
            for (pos, &orig_idx) in pending.iter().enumerate() {
                let local_id = pos + 1;
                if let Some(raw) = parsed_map.get(&local_id) {
                    let answer = raw.trim().to_string();
                    if !answer.is_empty() && validate(orig_idx, &answer) {
                        results[orig_idx] = Some(answer);
                        continue;
                    }
                    if !answer.is_empty() {
                        tracing::warn!(
                            "AI 大模型整题返回的答案类型与题目类型不符，已舍弃 [{}]: {} (返回: {})",
                            questions[orig_idx].q_type,
                            questions[orig_idx].title,
                            preview_rejected_answer(&answer)
                        );
                    }
                }
                next_pending.push(orig_idx);
            }

            pending = next_pending;
        }

        results
    }

    /// 执行单次 OpenAI 兼容请求并返回模型回答正文
    async fn request_once(&self, messages: &[serde_json::Value]) -> Option<String> {
        // 等待请求间隔
        self.wait_for_interval().await;

        // 构造 OpenAI 兼容请求
        let url = format!("{}/chat/completions", self.endpoint.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": self.model,
            "messages": messages,
        });

        let resp = match self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.key))
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("AI 大模型查询网络错误: {}", e);
                return None;
            }
        };

        if resp.status().as_u16() != 200 {
            tracing::error!("AI 大模型查询失败: HTTP {}", resp.status());
            return None;
        }

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                tracing::error!("AI 大模型响应解析失败: {}", e);
                return None;
            }
        };

        // 提取回复内容（content 有非空白正文时用正文，否则回退 reasoning_content）
        Some(extract_message_answer_text(&json["choices"][0]["message"]))
    }

    /// 解析 AI 响应，提取 Answer 数组
    fn parse_ai_response(&self, content: &str) -> Option<String> {
        // 移除可能的 Markdown JSON 包装
        let cleaned = remove_md_json_wrapper(content);

        // 解析 JSON（只记异常与长度，不把模型原文落盘，避免泄露题干/个人信息）
        let parsed: serde_json::Value = match serde_json::from_str(&cleaned) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(
                    "无法解析大模型输出内容: {}; 待解析文本长度 {} 字符",
                    e,
                    content.chars().count()
                );
                return None;
            }
        };

        // 提取 Answer 数组
        if let Some(arr) = parsed["Answer"].as_array() {
            let answers: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect();
            let joined = answers.join("\n").trim().to_string();
            if joined.is_empty() {
                None
            } else {
                Some(joined)
            }
        } else {
            tracing::error!(
                "无法解析大模型输出内容: 缺少 Answer 字段; 待解析文本长度 {} 字符",
                content.chars().count()
            );
            None
        }
    }

    /// 等待请求间隔
    ///
    /// 用"下一次允许时间"语义（而不是上次请求时间）来正确处理并发预占：
    /// - 当前时刻 < 下次允许时间 → 排在下次允许时间之后，按 min_interval 排队
    /// - 当前时刻 ≥ 下次允许时间 → 立即放行，更新下次允许时间为 now + min_interval
    /// 这样可以避免向 last_request_time 写入未来时间戳导致 elapsed() 在"未来时刻"
    /// 上恒为 0、节流近似失效的 bug。
    async fn wait_for_interval(&self) {
        let sleep_duration = {
            let mut next_allowed = self.last_request_time.lock().await;
            let min_interval = std::time::Duration::from_secs(self.min_interval_secs as u64);
            let now = Instant::now();
            match *next_allowed {
                Some(allowed_at) if allowed_at > now => {
                    let sleep_time = allowed_at - now;
                    tracing::debug!("AI 请求间隔过短，等待 {:?}", sleep_time);
                    // 预占下一个时间槽：把下次允许时间推到 allowed_at + interval
                    *next_allowed = Some(allowed_at + min_interval);
                    Some(sleep_time)
                }
                _ => {
                    *next_allowed = Some(now + min_interval);
                    None
                }
            }
        };
        if let Some(d) = sleep_duration {
            tokio::time::sleep(d).await;
        }
    }

    /// 检查连接
    ///
    /// 对应 Python AI.check_llm_connection()
    pub async fn check_connection(&self) -> bool {
        tracing::info!("正在检查 AI 大模型连接...");

        let url = format!("{}/chat/completions", self.endpoint.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "user", "content": "你好，请回答：1+1 等于几？只回答数字。" }
            ],
            "max_tokens": 2000,
        });

        let resp = match self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.key))
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("AI 大模型连接检查失败: {}", e);
                return false;
            }
        };

        if resp.status().as_u16() != 200 {
            tracing::error!("AI 大模型连接检查失败: HTTP {}", resp.status());
            return false;
        }

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                tracing::error!("AI 大模型连接检查响应解析失败: {}", e);
                return false;
            }
        };

        let has_content = !extract_message_answer_text(&json["choices"][0]["message"])
            .trim()
            .is_empty();

        if has_content {
            tracing::info!("AI 大模型连接检查成功");
        } else {
            tracing::error!("AI 大模型连接检查失败: 未收到响应");
        }
        has_content
    }

    /// 名称
    pub fn name(&self) -> &str {
        "AI大模型答题"
    }
}

/// 取出模型的回答正文
///
/// 对应 Python: message_answer_text()
/// 推理型模型（thinking 模式）可能 message.content 为空或仅空白，
/// 真正的答案只出现在 reasoning_content 里，这里做统一兜底。
pub fn extract_message_answer_text(message: &serde_json::Value) -> String {
    let content = message["content"].as_str().unwrap_or("");
    if !content.trim().is_empty() {
        return content.to_string();
    }
    message["reasoning_content"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// 将章节检测错误反馈转为提示词文本
///
/// 对应 Python: AI._build_work_feedback_text()
pub fn build_work_feedback_text(feedback: Option<&[String]>) -> Option<String> {
    let items = feedback?;
    if items.is_empty() {
        return None;
    }
    let mut lines = vec![
        "你上一次作答的章节检测中有以下题目回答错误，请根据题目与正确答案仔细思考错因，纠正你的判断，本次作答务必保证每道题都正确：".to_string()
    ];
    for item in items {
        lines.push(item.clone());
    }
    Some(lines.join("\n"))
}

/// 移除 Markdown JSON 代码块包装
///
/// 对应 Python: remove_md_json_wrapper()
fn remove_md_json_wrapper(md_str: &str) -> String {
    let re = md_json_re();
    match re.captures(md_str) {
        Some(caps) => caps.get(1).map(|m| m.as_str().trim().to_string()).unwrap_or_else(|| md_str.trim().to_string()),
        None => md_str.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remove_md_json_wrapper_no_wrapper() {
        let input = r#"{"Answer": ["选项A"]}"#;
        assert_eq!(remove_md_json_wrapper(input), input.trim());
    }

    #[test]
    fn test_remove_md_json_wrapper_with_json_block() {
        let input = "```json\n{\"Answer\": [\"选项A\"]}\n```";
        assert_eq!(remove_md_json_wrapper(input), r#"{"Answer": ["选项A"]}"#);
    }

    #[test]
    fn test_remove_md_json_wrapper_with_plain_block() {
        let input = "```\n{\"Answer\": [\"B\"]}\n```";
        assert_eq!(remove_md_json_wrapper(input), r#"{"Answer": ["B"]}"#);
    }

    #[test]
    fn test_parse_ai_response() {
        let ai = TikuAi::new("http://localhost", "key", "model", "", 0, 0);
        let content = r#"{"Answer": ["选项A内容"]}"#;
        assert_eq!(ai.parse_ai_response(content), Some("选项A内容".to_string()));
    }

    #[test]
    fn test_extract_message_answer_text_fallback_to_reasoning() {
        let msg_content = serde_json::json!({
            "content": "{\"Answer\": [\"A\"]}",
            "reasoning_content": "thinking"
        });
        assert_eq!(
            extract_message_answer_text(&msg_content),
            "{\"Answer\": [\"A\"]}"
        );

        let msg_whitespace = serde_json::json!({
            "content": "   \n\t ",
            "reasoning_content": "{\"Answer\": [\"B\"]}"
        });
        assert_eq!(
            extract_message_answer_text(&msg_whitespace),
            "{\"Answer\": [\"B\"]}"
        );

        let msg_null = serde_json::json!({
            "content": null,
            "reasoning_content": "{\"Answer\": [\"C\"]}"
        });
        assert_eq!(
            extract_message_answer_text(&msg_null),
            "{\"Answer\": [\"C\"]}"
        );
    }

    #[test]
    fn test_build_work_feedback_text() {
        assert!(build_work_feedback_text(None).is_none());
        assert!(build_work_feedback_text(Some(&[])).is_none());
        let fb = vec!["- 题目：1+1\n  正确答案：2".to_string()];
        let text = build_work_feedback_text(Some(&fb)).unwrap();
        assert!(text.contains("上一次作答的章节检测"));
        assert!(text.contains("正确答案：2"));
    }

    #[test]
    fn test_parse_ai_response_multiple() {
        let ai = TikuAi::new("http://localhost", "key", "model", "", 0, 0);
        let content = r#"{"Answer": ["答案1", "答案2"]}"#;
        assert_eq!(
            ai.parse_ai_response(content),
            Some("答案1\n答案2".to_string())
        );
    }

    #[test]
    fn test_parse_ai_response_invalid() {
        let ai = TikuAi::new("http://localhost", "key", "model", "", 0, 0);
        assert!(ai.parse_ai_response("这不是JSON").is_none());
    }

    #[test]
    fn test_option_letter_cleaning() {
        let re = option_letter_re();
        assert_eq!(re.replace("A 选项内容", "").as_ref(), "选项内容");
        assert_eq!(re.replace("B选项内容", "").as_ref(), "选项内容");
        assert_eq!(re.replace("C  选项", "").as_ref(), "选项"); // \s* 贪婪匹配所有空格
    }

    async fn spawn_mock_ai_server(
        responses: Vec<(u16, String)>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let idx = counter_clone.fetch_add(1, Ordering::SeqCst);
                // 完整读完请求头和 Content-Length 对应的请求体，避免长请求体在提前回写/关连接时触发 TCP RST
                let mut req_bytes = Vec::new();
                let mut buf = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    req_bytes.extend_from_slice(&buf[..n]);
                    if expected_total.is_none() {
                        if let Some(pos) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let header_end = pos + 4;
                            let headers_str = String::from_utf8_lossy(&req_bytes[..pos]);
                            let content_len = headers_str
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            expected_total = Some(header_end + content_len);
                        }
                    }
                    if let Some(total) = expected_total {
                        if req_bytes.len() >= total {
                            break;
                        }
                    }
                }
                let (status, body) = responses
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| (500, "{}".to_string()));
                let reason = if status == 200 { "OK" } else { "Internal Server Error" };
                let http_resp = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    reason,
                    body.len(),
                    body
                );
                let _ = socket.write_all(http_resp.as_bytes()).await;
            }
        });

        (format!("http://{}", addr), counter)
    }

    fn openai_ok_body(content: &str) -> String {
        serde_json::json!({
            "choices": [{
                "message": {
                    "content": content
                }
            }]
        })
        .to_string()
    }

    #[tokio::test]
    async fn test_retry_succeeds_after_failures() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (500, "{}".to_string()),
            (200, openai_ok_body("不是合法JSON")),
            (200, openai_ok_body(r#"{"Answer": ["选项A"]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let ans = ai.query("测试题", "single", "A 选项A\nB 选项B").await;
        assert_eq!(ans, Some("选项A".to_string()));
        assert_eq!(counter.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_retry_exhausted_returns_none() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (500, "{}".to_string()),
            (200, openai_ok_body("")),
            (200, openai_ok_body(r#"{"Answer": []}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let ans = ai.query("测试题", "single", "A 选项A\nB 选项B").await;
        assert!(ans.is_none());
        assert_eq!(counter.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_retry_zero_only_attempts_once() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (500, "{}".to_string()),
            (200, openai_ok_body(r#"{"Answer": ["选项A"]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 0);
        let ans = ai.query("测试题", "single", "A 选项A\nB 选项B").await;
        assert!(ans.is_none());
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_retry_when_validator_rejects_answer() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body(r#"{"Answer": ["正确"]}"#)),
            (200, openai_ok_body(r#"{"Answer": ["选项B"]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let ans = ai
            .query_with_feedback_checked("测试题", "single", "A 选项A\nB 选项B", None, |a| {
                a != "正确"
            })
            .await;
        assert_eq!(ans, Some("选项B".to_string()));
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_parse_batch_ai_response_variants() {
        let wrapped = "答案如下：\n```json\n{\"answers\": [{\"id\": \"第1题\", \"answer\": \"选项A\"}, {\"id\": \"2\", \"answer\": [true]}]}\n```";
        let map = parse_batch_ai_response(wrapped, 2).unwrap();
        assert_eq!(map.get(&1).map(String::as_str), Some("选项A"));
        assert_eq!(map.get(&2).map(String::as_str), Some("正确"));

        let mapped = parse_batch_ai_response(r#"{"1": ["选项A"], "2": "错误"}"#, 2).unwrap();
        assert_eq!(mapped.get(&1).map(String::as_str), Some("选项A"));
        assert_eq!(mapped.get(&2).map(String::as_str), Some("错误"));

        // 仅含 1 题时兼容单题 Answer / Answers 简写
        let single_obj = parse_batch_ai_response(r#"{"Answer": ["光合作用"]}"#, 1).unwrap();
        assert_eq!(single_obj.get(&1).map(String::as_str), Some("光合作用"));

        let single_arr = parse_batch_ai_response(r#"{"Answers": ["苹果", "香蕉"]}"#, 1).unwrap();
        assert_eq!(single_arr.get(&1).map(String::as_str), Some("苹果\n香蕉"));
    }

    #[tokio::test]
    async fn test_whole_work_query_merges_all_types_and_large_count_into_single_call() {
        use std::sync::atomic::Ordering;

        let long_title = format!("超长题干：{}", "测试背景内容".repeat(1200));
        let batch_json = serde_json::json!({
            "Answers": [
                {"id": 1, "Answer": ["光合作用"]},
                {"id": 2, "Answer": ["苹果", "香蕉"]},
                {"id": 3, "Answer": ["正确"]},
                {"id": 4, "Answer": ["H2O"]},
                {"id": 5, "Answer": ["这是简答题完整答案"]},
                {"id": 6, "Answer": ["选项B"]},
                {"id": 7, "Answer": ["其他题答案"]}
            ]
        })
        .to_string();
        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body(&batch_json)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let qs = vec![
            BatchQuestion { title: &long_title, q_type: "single", options: "A 光合作用\nB 呼吸作用" },
            BatchQuestion { title: "题2", q_type: "multiple", options: "A 苹果\nB 香蕉\nC 石头" },
            BatchQuestion { title: "题3", q_type: "judgement", options: "" },
            BatchQuestion { title: "题4", q_type: "completion", options: "" },
            BatchQuestion { title: "题5", q_type: "shortanswer", options: "" },
            BatchQuestion { title: "题6", q_type: "single", options: "A 选项A\nB 选项B" },
            BatchQuestion { title: "题7", q_type: "unknown", options: "" },
        ];
        let answers = ai
            .query_batch_with_feedback_checked(&qs, None, |_, _| true)
            .await;

        assert_eq!(
            answers,
            vec![
                Some("光合作用".to_string()),
                Some("苹果\n香蕉".to_string()),
                Some("正确".to_string()),
                Some("H2O".to_string()),
                Some("这是简答题完整答案".to_string()),
                Some("选项B".to_string()),
                Some("其他题答案".to_string()),
            ]
        );
        // 整道大题（含简答题、超过 5 题且超过 6000 字符）仅触发 1 次 API 调用
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_whole_work_query_partial_missing_retries_remaining_in_one_call() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body(r#"{"Answers": [{"id": 1, "Answer": ["光合作用"]}]}"#)),
            (200, openai_ok_body(r#"{"Answers": [{"id": 1, "Answer": ["正确"]}, {"id": 2, "Answer": ["简答内容"]}]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let qs = vec![
            BatchQuestion { title: "题1", q_type: "single", options: "A 光合作用\nB 呼吸作用" },
            BatchQuestion { title: "题2", q_type: "judgement", options: "" },
            BatchQuestion { title: "题3", q_type: "shortanswer", options: "" },
        ];
        let answers = ai
            .query_batch_with_feedback_checked(&qs, None, |_, _| true)
            .await;

        assert_eq!(
            answers,
            vec![
                Some("光合作用".to_string()),
                Some("正确".to_string()),
                Some("简答内容".to_string()),
            ]
        );
        // 首次 1 次整题提问 + 重试剩余 2 题合并 1 次，共 2 次调用
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_whole_work_query_invalid_format_retries_whole_without_splitting() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body("不是合法JSON")),
            (200, openai_ok_body(r#"{"Answers": [{"id": 1, "Answer": ["光合作用"]}, {"id": 2, "Answer": ["正确"]}]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 2);
        let qs = vec![
            BatchQuestion { title: "题1", q_type: "single", options: "A 光合作用\nB 呼吸作用" },
            BatchQuestion { title: "题2", q_type: "judgement", options: "" },
        ];
        let answers = ai
            .query_batch_with_feedback_checked(&qs, None, |_, _| true)
            .await;

        assert_eq!(
            answers,
            vec![Some("光合作用".to_string()), Some("正确".to_string())]
        );
        // 格式异常后不拆分为逐题提问，而是整题重试一次，总计 2 次调用
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_whole_work_query_single_question_accepts_single_answer_format() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body(r#"{"Answer": ["光合作用"]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 1);
        let qs = vec![BatchQuestion {
            title: "题1",
            q_type: "single",
            options: "A 光合作用\nB 呼吸作用",
        }];
        let answers = ai
            .query_batch_with_feedback_checked(&qs, None, |_, _| true)
            .await;

        assert_eq!(answers, vec![Some("光合作用".to_string())]);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_whole_work_query_retry_zero_only_attempts_once() {
        use std::sync::atomic::Ordering;

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body("不是合法JSON")),
            (200, openai_ok_body(r#"{"Answers": [{"id": 1, "Answer": ["光合作用"]}, {"id": 2, "Answer": ["正确"]}]}"#)),
        ])
        .await;

        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 0);
        let qs = vec![
            BatchQuestion { title: "题1", q_type: "single", options: "A 光合作用\nB 呼吸作用" },
            BatchQuestion { title: "题2", q_type: "judgement", options: "" },
        ];
        let answers = ai
            .query_batch_with_feedback_checked(&qs, None, |_, _| true)
            .await;

        assert_eq!(answers, vec![None, None]);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_whole_work_query_stops_retrying_when_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (endpoint, counter) = spawn_mock_ai_server(vec![
            (200, openai_ok_body("不是合法JSON")),
            (200, openai_ok_body(r#"{"Answers": [{"id": 1, "Answer": ["光合作用"]}]}"#)),
        ])
        .await;

        let is_running = AtomicBool::new(false);
        let is_paused = AtomicBool::new(false);
        let ctrl = RunControl {
            is_running: &is_running,
            is_paused: &is_paused,
        };
        let ai = TikuAi::new(&endpoint, "key", "model", "", 0, 5);
        let qs = vec![BatchQuestion {
            title: "题1",
            q_type: "single",
            options: "A 光合作用\nB 呼吸作用",
        }];
        let answers = ai
            .query_batch_with_feedback_checked_with_control(&qs, None, Some(ctrl), |_, _| true)
            .await;

        assert_eq!(answers, vec![None]);
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }
}
