//! 文档任务 API
//!
//! 对齐超星官网 `/ananas/ueditor/documentJob.js` 的 `finishJob()` 上报逻辑：
//! - 优先调用新版 `/mooc-ans/job/document`（404 时回退 `/ananas/job/document`）
//! - 携带 `knowledgeid`（优先取 `job_info.knowledgeid`，回退从 `otherinfo` 提取）
//! - 携带 `checkMicroTopic=true`、`microTopicId`、`courseEngineInfo=false` 与 `Referer`
//! - 校验响应 JSON 的 `status` 字段为真才判成功

use std::sync::OnceLock;

use regex::Regex;

use crate::api::client::HttpClient;
use crate::error::AppError;
use crate::models::job::{Job, JobInfo};
use crate::models::video::StudyResult;

const DOCUMENT_REFERER: &str = "https://mooc1.chaoxing.com/ananas/modules/pdf/index.html";

/// 缓存 nodeId 正则（兼容末尾有无 `-`）
static NODE_ID_RE: OnceLock<Regex> = OnceLock::new();

fn node_id_regex() -> &'static Regex {
    NODE_ID_RE.get_or_init(|| Regex::new(r"nodeId_([^&-]+)").unwrap())
}

/// 提取 knowledgeid：优先使用章节元数据，缺失时再从 otherinfo 正则兜底
fn resolve_knowledge_id<'a>(job_info: &'a JobInfo, otherinfo: &'a str) -> &'a str {
    if !job_info.knowledgeid.is_empty() {
        return &job_info.knowledgeid;
    }
    node_id_regex()
        .captures(otherinfo)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or("")
}

/// 校验文档上报 JSON 响应是否成功（对齐 documentJob.js `if (r.status)`）
fn parse_document_status(body: &str) -> Result<bool, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("响应 JSON 解析失败: {}", e))?;
    let ok = json
        .get("status")
        .map(|v| {
            v.as_bool()
                .or_else(|| v.as_i64().map(|n| n != 0))
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if ok {
        Ok(true)
    } else {
        let msg = json
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("平台返回 status=false");
        Err(msg.to_string())
    }
}

/// 学习文档任务
pub async fn study_document(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    job: &Job,
    job_info: &JobInfo,
) -> Result<StudyResult, AppError> {
    let knowledge_id = resolve_knowledge_id(job_info, &job.otherinfo);
    let micro_topic_id = job
        .property
        .get("microTopicId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string();

    let params = [
        ("jobid", job.jobid.as_str()),
        ("knowledgeid", knowledge_id),
        ("courseid", course_id),
        ("clazzid", clazz_id),
        ("jtoken", job.jtoken.as_str()),
        ("checkMicroTopic", "true"),
        ("microTopicId", micro_topic_id),
        ("courseEngineInfo", "false"),
        ("_dc", timestamp.as_str()),
    ];

    let mut resp = client
        .client
        .get("https://mooc1.chaoxing.com/mooc-ans/job/document")
        .query(&params)
        .header("Referer", DOCUMENT_REFERER)
        .send()
        .await?;

    // 兼容少数旧网关仅开放 /ananas/job/document 的场景
    if resp.status().as_u16() == 404 {
        resp = client
            .client
            .get("https://mooc1.chaoxing.com/ananas/job/document")
            .query(&params)
            .header("Referer", DOCUMENT_REFERER)
            .send()
            .await?;
    }

    if resp.status().as_u16() != 200 {
        tracing::error!("文档任务失败: HTTP {}", resp.status());
        return Ok(StudyResult::Error);
    }

    let body = resp.text().await?;
    match parse_document_status(&body) {
        Ok(true) => {
            tracing::info!("文档任务完成: {}", job.jobid);
            Ok(StudyResult::Success)
        }
        Ok(false) | Err(_) => {
            let reason = parse_document_status(&body).err().unwrap_or_default();
            tracing::error!("文档任务平台未确认完成 ({}): {}", job.jobid, reason);
            Ok(StudyResult::Error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_knowledge_id_prefers_job_info_and_handles_no_trailing_dash() {
        let mut info = JobInfo::default();
        info.knowledgeid = "99999".to_string();
        assert_eq!(resolve_knowledge_id(&info, "nodeId_12345-cpi_1"), "99999");

        let empty_info = JobInfo::default();
        assert_eq!(resolve_knowledge_id(&empty_info, "nodeId_12345-cpi_1"), "12345");
        assert_eq!(resolve_knowledge_id(&empty_info, "nodeId_12345"), "12345");
    }

    #[test]
    fn test_parse_document_status_checks_status_flag() {
        assert!(parse_document_status(r#"{"status":true,"msg":"ok"}"#).is_ok());
        assert!(parse_document_status(r#"{"status":false,"msg":"token失效"}"#).is_err());
        assert!(parse_document_status(r#"{"msg":"missing status"}"#).is_err());
    }
}
