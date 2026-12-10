//! 言溪题库
//!
//! 对应 Python TikuYanxi 类
//! API: https://tk.enncy.cn/query
//! 支持多 token 轮换、瞬时故障重试（401/403 不重试）、严格响应类型校验

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use reqwest::Client;
use serde_json::{Map, Value};
use tracing;

const QUERY_TIMEOUT_SECS: u64 = 30;
const QUERY_RETRY_TIMES: u32 = 3;
const RETRY_BACKOFF_SECS: f64 = 1.5;

/// 解析后的言溪响应契约
#[derive(Debug, Clone, PartialEq)]
struct ParsedYanxiResponse {
    code: i64,
    data: Option<Map<String, Value>>,
    message: String,
}

/// 言溪题库
pub struct TikuYanxi {
    api: String,
    tokens: Vec<String>,
    current_token_index: AtomicUsize,
    remaining_times: AtomicI64,
    client: Client,
}

impl TikuYanxi {
    /// 从逗号分隔的 token 字符串创建
    pub fn new(tokens: &str) -> Self {
        let token_list: Vec<String> = tokens
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        Self {
            api: "https://tk.enncy.cn/query".to_string(),
            tokens: token_list,
            current_token_index: AtomicUsize::new(0),
            remaining_times: AtomicI64::new(100),
            client: Client::builder()
                .danger_accept_invalid_certs(true)
                .timeout(Duration::from_secs(QUERY_TIMEOUT_SECS))
                .build()
                .unwrap_or_default(),
        }
    }

    /// 查询题目答案
    ///
    /// 对应 Python TikuYanxi._query()
    /// - 仅对瞬时故障（网络异常/429/5xx/响应无法解析）有限重试
    /// - 401/403 属于鉴权问题，直接放弃当前查询，交由上层处理
    /// - 当前 token 次数不足时自动切换下一个 token 并重新查询
    pub async fn query(&self, title: &str, _q_type: &str, _options: &str) -> Option<String> {
        if self.tokens.is_empty() {
            tracing::error!("言溪题库: 未配置 token");
            return None;
        }

        self.query_with_retry(title, 0).await
    }

    /// 带重试的查询（token 用完时自动切换；瞬时故障指数退避重试）
    async fn query_with_retry(&self, title: &str, initial_depth: usize) -> Option<String> {
        let mut retry_depth = initial_depth;

        'token_loop: loop {
            if retry_depth >= self.tokens.len() {
                tracing::error!("言溪题库: 所有 TOKEN 已用完");
                return None;
            }

            let index = self.current_token_index.load(Ordering::SeqCst);
            let token = &self.tokens[index % self.tokens.len()];

            for attempt in 1..=QUERY_RETRY_TIMES {
                let resp = match self
                    .client
                    .get(&self.api)
                    .query(&[("question", title), ("token", token.as_str())])
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::error!(
                            "言溪题库查询异常 ({}/{}): {}",
                            attempt,
                            QUERY_RETRY_TIMES,
                            e
                        );
                        if attempt < QUERY_RETRY_TIMES {
                            self.sleep_retry(attempt, "查询异常").await;
                            continue;
                        }
                        return None;
                    }
                };

                let status = resp.status().as_u16();
                let body_text = match resp.text().await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::error!(
                            "言溪题库读取响应失败 ({}/{}): {}",
                            attempt,
                            QUERY_RETRY_TIMES,
                            e
                        );
                        if attempt < QUERY_RETRY_TIMES {
                            self.sleep_retry(attempt, "响应异常").await;
                            continue;
                        }
                        return None;
                    }
                };

                let Some(parsed) = parse_yanxi_response(status, &body_text) else {
                    // 401/403: token 无效/无权限，换 token 由上层处理，重试无意义
                    if status == 401 || status == 403 {
                        tracing::error!(
                            "言溪题库鉴权失败(状态码 {}), 放弃本次查询",
                            status
                        );
                        return None;
                    }
                    if attempt < QUERY_RETRY_TIMES {
                        self.sleep_retry(attempt, "响应异常").await;
                        continue;
                    }
                    return None;
                };

                let answer_val = parsed.data.as_ref().and_then(|d| d.get("answer"));
                let answer_text = value_to_trimmed_string(answer_val);

                if parsed.code == 0 {
                    let current_times = self.remaining_times.load(Ordering::SeqCst);
                    if current_times == 0 || answer_text.contains("次数不足") {
                        tracing::info!("言溪题库: TOKEN 查询次数不足，将会更换并重新搜题");
                        self.current_token_index.fetch_add(1, Ordering::SeqCst);
                        self.remaining_times.store(100, Ordering::SeqCst);
                        retry_depth += 1;
                        continue 'token_loop;
                    }

                    let remaining_desc = parsed
                        .data
                        .as_ref()
                        .and_then(|d| d.get("times"))
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| format!("{}(仅参考)", current_times));
                    tracing::error!(
                        "言溪题库查询失败: 剩余查询数={}, 消息={}",
                        remaining_desc,
                        parsed.message
                    );
                    return None;
                }

                // 查询成功：times 缺失时保留原值
                if let Some(t) = parsed
                    .data
                    .as_ref()
                    .and_then(|d| d.get("times"))
                    .and_then(|v| v.as_i64())
                {
                    self.remaining_times.store(t, Ordering::SeqCst);
                }

                if answer_text.is_empty() {
                    tracing::info!("言溪题库未命中: {}", parsed.message);
                    return None;
                }

                return Some(answer_text);
            }

            return None;
        }
    }

    async fn sleep_retry(&self, attempt: u32, reason: &str) {
        let sleep_secs = RETRY_BACKOFF_SECS * (attempt as f64);
        tracing::warn!(
            "言溪题库{}，{:.1}s 后重试 ({}/{})",
            reason,
            sleep_secs,
            attempt,
            QUERY_RETRY_TIMES
        );
        tokio::time::sleep(Duration::from_secs_f64(sleep_secs)).await;
    }

    /// 名称
    pub fn name(&self) -> &str {
        "言溪题库"
    }
}

/// 严格解析言溪响应，统一归一化 code 为 i64，校验 data 为对象或 null
fn parse_yanxi_response(status: u16, body_text: &str) -> Option<ParsedYanxiResponse> {
    if status != 200 {
        tracing::error!("言溪题库查询失败: 状态码 {}, 响应: {}", status, body_text);
        return None;
    }

    let res_json: Value = match serde_json::from_str(body_text) {
        Ok(v) => v,
        Err(_) => {
            tracing::error!("言溪题库查询失败: 响应不是有效JSON: {}", body_text);
            return None;
        }
    };

    let Some(obj) = res_json.as_object() else {
        tracing::error!("言溪题库查询失败: 响应JSON格式异常");
        return None;
    };

    // code 归一化：允许整数或整数字符串，拒绝 bool 及非数字字符串
    let code = match obj.get("code") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) => i,
            None => {
                tracing::error!("言溪题库查询失败: code格式异常 {}", n);
                return None;
            }
        },
        Some(Value::String(s)) => match s.trim().parse::<i64>() {
            Ok(i) => i,
            Err(_) => {
                tracing::error!("言溪题库查询失败: code格式异常 {:?}", s);
                return None;
            }
        },
        Some(other) => {
            tracing::error!("言溪题库查询失败: code格式异常 {}", other);
            return None;
        }
    };

    // data 只允许 null 或 object，拒绝 list/primitive
    let data = match obj.get("data") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map.clone()),
        Some(other) => {
            tracing::error!("言溪题库查询失败: data格式异常 {}", other);
            return None;
        }
    };

    let message = match obj.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };

    Some(ParsedYanxiResponse {
        code,
        data,
        message,
    })
}

fn value_to_trimmed_string(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(other) => other.to_string().trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_with_tokens() {
        let tiku = TikuYanxi::new("token1, token2, token3");
        assert_eq!(tiku.tokens.len(), 3);
        assert_eq!(tiku.tokens[0], "token1");
        assert_eq!(tiku.tokens[1], "token2");
        assert_eq!(tiku.tokens[2], "token3");
    }

    #[test]
    fn test_new_with_empty_tokens() {
        let tiku = TikuYanxi::new("");
        assert!(tiku.tokens.is_empty());
    }

    #[test]
    fn test_new_with_single_token() {
        let tiku = TikuYanxi::new("single_token");
        assert_eq!(tiku.tokens.len(), 1);
    }

    #[test]
    fn test_name() {
        let tiku = TikuYanxi::new("t1");
        assert_eq!(tiku.name(), "言溪题库");
    }

    #[test]
    fn test_parse_response_string_codes_and_types() {
        let r0 = parse_yanxi_response(200, r#"{"code":"0","data":{"answer":"fail"},"message":"err"}"#).unwrap();
        assert_eq!(r0.code, 0);

        let r1 = parse_yanxi_response(200, r#"{"code":"1","data":{"answer":"A","times":42},"message":"ok"}"#).unwrap();
        assert_eq!(r1.code, 1);

        // 非法 code（字符串 error 或 bool）返回 None
        assert!(parse_yanxi_response(200, r#"{"code":"error","data":{}}"#).is_none());
        assert!(parse_yanxi_response(200, r#"{"code":true,"data":{}}"#).is_none());

        // list 类型 data 返回 None（避免误当 dict 处理）
        assert!(parse_yanxi_response(200, r#"{"code":1,"data":[]}"#).is_none());
        assert!(parse_yanxi_response(200, r#"{"code":1,"data":["x"]}"#).is_none());

        // null data 和非字符串 message 应安全解析
        let rn = parse_yanxi_response(200, r#"{"code":0,"data":null,"message":500}"#).unwrap();
        assert_eq!(rn.code, 0);
        assert!(rn.data.is_none());
        assert_eq!(rn.message, "500");

        // 非 200 和非 JSON 返回 None
        assert!(parse_yanxi_response(502, "bad gateway").is_none());
        assert!(parse_yanxi_response(200, "not json").is_none());
    }
}
