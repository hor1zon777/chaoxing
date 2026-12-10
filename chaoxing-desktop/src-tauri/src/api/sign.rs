//! 自动签到 API
//!
//! 对应 Python api/base.py (get_activity_list / pre_sign / sign_in_normal)
//! 及 api/process.py (pending_sign_activities / sign_succeeded / sign_in_course)

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::api::client::HttpClient;
use crate::error::AppError;

/// 活动状态：进行中
const ACTIVITY_STATUS_ACTIVE: i64 = 1;

/// 签到接口返回纯文本：完整白名单比对，避免 "unsuccessful" 被子串匹配误判为成功
const SIGN_DONE_TEXTS: &[&str] = &[
    "success",
    "successful",
    "签到成功",
    "已经签到",
    "您已经签到",
    "已签到",
];

const SIGN_TEXT_PUNCT: &[char] = &[
    '.', '!', '。', '！', ',', '，', ';', '；', ' ', '\t', '\r', '\n',
];

/// 待执行的签到活动
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSignActivity {
    pub active_id: String,
    pub name: String,
}

/// 根据签到接口返回的文本判断签到是否完成
pub fn sign_succeeded(result: &str) -> bool {
    let trimmed = result
        .trim()
        .to_lowercase()
        .trim_matches(SIGN_TEXT_PUNCT)
        .to_string();
    SIGN_DONE_TEXTS.contains(&trimmed.as_str())
}

/// 从活动列表里挑出正在进行中的签到活动
pub fn pending_sign_activities(activities: &[Value]) -> Vec<PendingSignActivity> {
    let mut pending = Vec::new();
    for item in activities {
        let active_type = match item.get("activeType") {
            Some(Value::String(s)) => s.trim().to_lowercase(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        if active_type != "2" && active_type != "sign" {
            continue;
        }

        let status_active = match item.get("status") {
            Some(Value::Number(n)) => n.as_i64() == Some(ACTIVITY_STATUS_ACTIVE),
            Some(Value::String(s)) => s.trim() == "1",
            _ => false,
        };
        if !status_active {
            continue;
        }

        let active_id = match item.get("activeId") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => {
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("签到");
                tracing::warn!("签到活动缺少 activeId, 已跳过: {}", name);
                continue;
            }
        };

        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("签到")
            .to_string();

        pending.push(PendingSignActivity { active_id, name });
    }
    pending
}

fn timestamp_millis() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// 获取课程活动列表
pub async fn get_activity_list(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
) -> Result<Vec<Value>, AppError> {
    let fid = client.get_fid().unwrap_or_default();
    let ts = timestamp_millis();
    let no_redirect = client.client_builder_no_redirect();
    let resp = no_redirect
        .get("https://mobilelearn.chaoxing.com/v2/apis/active/student/activelist")
        .query(&[
            ("fid", fid.as_str()),
            ("courseId", course_id),
            ("classId", clazz_id),
            ("showNotStartedActive", "0"),
            ("_", ts.as_str()),
        ])
        .send()
        .await?;

    if resp.status().as_u16() != 200 {
        tracing::error!("获取课程活动列表失败: HTTP {}", resp.status());
        return Ok(Vec::new());
    }

    let data: Value = resp
        .json()
        .await
        .map_err(|e| AppError::Parse(format!("活动列表 JSON 解析失败: {}", e)))?;

    if data["result"].as_i64() != Some(1) {
        tracing::error!(
            "获取课程活动列表返回异常状态: result={}, msg={}",
            data["result"],
            data["errorMsg"]
        );
        return Ok(Vec::new());
    }

    Ok(data["data"]["activeList"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

/// 预签到请求
pub async fn pre_sign(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    activity_id: &str,
) -> Result<String, AppError> {
    let uid = client.get_uid().unwrap_or_default();
    let resp = client
        .client
        .get("https://mobilelearn.chaoxing.com/newsign/preSign")
        .query(&[
            ("general", "1"),
            ("sys", "1"),
            ("ls", "1"),
            ("appType", "15"),
            ("tid", ""),
            ("ut", "s"),
            ("uid", uid.as_str()),
            ("activePrimaryId", activity_id),
            ("courseId", course_id),
            ("classId", clazz_id),
        ])
        .send()
        .await?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if status.as_u16() != 200 {
        tracing::error!("预签到失败: HTTP {}, message: {}", status, text);
    }
    Ok(text)
}

/// 执行普通签到
pub async fn sign_in_normal(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    activity_id: &str,
) -> Result<String, AppError> {
    let uid = client.get_uid().unwrap_or_default();
    let fid = client.get_fid().unwrap_or_default();
    let resp = client
        .client
        .get("https://mobilelearn.chaoxing.com/pptSign/stuSignajax")
        .query(&[
            ("activeId", activity_id),
            ("uid", uid.as_str()),
            ("fid", fid.as_str()),
            ("courseId", course_id),
            ("classId", clazz_id),
            ("clientip", ""),
            ("objectId", "aaa"),
            ("name", ""),
            ("useragent", ""),
            ("latitude", "-1"),
            ("longitude", "-1"),
            ("appType", "15"),
        ])
        .send()
        .await?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if status.as_u16() != 200 {
        tracing::error!("签到请求失败: HTTP {}, message: {}", status, text);
    }
    Ok(text)
}

/// 完成单个课程当前正在进行的所有签到（异常只记日志不影响刷课）
pub async fn sign_in_course(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    course_title: &str,
) -> usize {
    let activities = match get_activity_list(client, course_id, clazz_id).await {
        Ok(list) => list,
        Err(e) => {
            tracing::error!("课程 [{}] 获取活动列表失败: {}", course_title, e);
            return 0;
        }
    };

    let pending = pending_sign_activities(&activities);
    if pending.is_empty() {
        tracing::info!("课程 [{}] 没有进行中的签到活动", course_title);
        return 0;
    }

    let mut signed = 0usize;
    for activity in pending {
        tracing::info!(
            "课程 [{}] 正在签到: {} (activeId={})",
            course_title,
            activity.name,
            activity.active_id
        );
        if let Err(e) = pre_sign(client, course_id, clazz_id, &activity.active_id).await {
            tracing::error!("课程 [{}] 预签到异常: {}", course_title, e);
            continue;
        }
        let result = match sign_in_normal(client, course_id, clazz_id, &activity.active_id).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("课程 [{}] 签到异常: {}", course_title, e);
                continue;
            }
        };

        if sign_succeeded(&result) {
            signed += 1;
            tracing::info!("课程 [{}] 签到完成: {}", course_title, result);
        } else {
            tracing::warn!(
                "课程 [{}] 签到未成功, 服务端返回: {}",
                course_title,
                result
            );
        }
    }

    signed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_sign_succeeded_exact_whitelist() {
        assert!(sign_succeeded("success"));
        assert!(sign_succeeded("  Success! "));
        assert!(sign_succeeded("successful."));
        assert!(sign_succeeded("签到成功！"));
        assert!(sign_succeeded("您已经签到"));
        assert!(sign_succeeded("已签到"));

        // 避免子串匹配误判
        assert!(!sign_succeeded("unsuccessful"));
        assert!(!sign_succeeded("距离签到位置 500 米"));
        assert!(!sign_succeeded("非本班学生"));
        assert!(!sign_succeeded(""));
    }

    #[test]
    fn test_pending_sign_activities_filtering() {
        let activities = vec![
            json!({"activeType": 2, "status": 1, "activeId": 1001, "name": "课堂签到"}),
            json!({"activeType": "sign", "status": 1, "activeId": "1002", "name": "字符串类型签到"}),
            json!({"activeType": 2, "status": 2, "activeId": 1003, "name": "已结束签到"}),
            json!({"activeType": 4, "status": 1, "activeId": 1004, "name": "抢答"}),
            json!({"activeType": 2, "status": 1, "name": "缺少ID"}),
        ];

        let pending = pending_sign_activities(&activities);
        assert_eq!(
            pending,
            vec![
                PendingSignActivity {
                    active_id: "1001".to_string(),
                    name: "课堂签到".to_string(),
                },
                PendingSignActivity {
                    active_id: "1002".to_string(),
                    name: "字符串类型签到".to_string(),
                },
            ]
        );
    }
}
