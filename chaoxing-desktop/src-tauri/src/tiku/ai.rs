//! AI 大模型答题（OpenAI 兼容接口）
//!
//! 对应 Python AI 类
//! 使用 reqwest 直接调用 OpenAI 兼容 API
//! 支持代理、请求间隔控制

use regex::Regex;
use reqwest::Client;
use std::sync::OnceLock;
use std::time::Instant;
use tokio::sync::Mutex;
use tracing;

/// Markdown JSON 包装清理正则
static MD_JSON_RE: OnceLock<Regex> = OnceLock::new();
/// 选项字母前缀清理正则
static OPTION_LETTER_RE: OnceLock<Regex> = OnceLock::new();

fn md_json_re() -> &'static Regex {
    MD_JSON_RE.get_or_init(|| Regex::new(r"(?s)^\s*```(?:json)?\s*(.*?)\s*```\s*$").unwrap())
}

fn option_letter_re() -> &'static Regex {
    OPTION_LETTER_RE.get_or_init(|| Regex::new(r"^[A-Z]\s*").unwrap())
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
                    .timeout(std::time::Duration::from_secs(120))
                    .build()
                    .unwrap_or_else(|e| {
                        tracing::error!("创建带代理的 AI HTTP 客户端失败: {}，回退为无代理", e);
                        Client::builder()
                            .timeout(std::time::Duration::from_secs(120))
                            .build()
                            .unwrap_or_default()
                    }),
                Err(e) => {
                    tracing::error!("AI 代理配置无效: {}，回退为无代理", e);
                    Client::builder()
                        .timeout(std::time::Duration::from_secs(120))
                        .build()
                        .unwrap_or_default()
                }
            }
        } else {
            Client::builder()
                .timeout(std::time::Duration::from_secs(120))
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
        let re = option_letter_re();
        let cleaned_options: Vec<String> = options
            .split('\n')
            .map(|o| re.replace(o, "").to_string())
            .collect();
        let options_text = cleaned_options.join("\n");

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

            if let Some(raw) = self.query_once(&messages).await {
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

        None
    }

    /// 执行单次 OpenAI 兼容请求并解析答案
    async fn query_once(&self, messages: &[serde_json::Value]) -> Option<String> {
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
        let content = extract_message_answer_text(&json["choices"][0]["message"]);
        self.parse_ai_response(&content)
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
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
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
}
