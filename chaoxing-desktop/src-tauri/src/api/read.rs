//! 阅读任务 API
//!
//! 对应 Python base.py study_read()，携带 Referer 并严格校验返回 JSON 的 status 字段

use crate::api::client::HttpClient;
use crate::error::AppError;
use crate::models::job::{Job, JobInfo};
use crate::models::video::StudyResult;

const READ_REFERER: &str = "https://mooc1.chaoxing.com/ananas/modules/read/index.html";

/// 校验阅读任务响应 JSON 的 status 字段
fn parse_read_response(json: &serde_json::Value) -> (bool, String) {
    let msg = json["msg"].as_str().unwrap_or("").to_string();
    let ok = json
        .get("status")
        .map(|v| {
            v.as_bool()
                .or_else(|| v.as_i64().map(|n| n != 0))
                .unwrap_or(false)
        })
        .unwrap_or(false);
    (ok, msg)
}

/// 学习阅读任务
pub async fn study_read(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    job: &Job,
    job_info: &JobInfo,
) -> Result<StudyResult, AppError> {
    let params = [
        ("jobid", job.jobid.as_str()),
        ("knowledgeid", job_info.knowledgeid.as_str()),
        ("jtoken", job.jtoken.as_str()),
        ("courseid", course_id),
        ("clazzid", clazz_id),
    ];

    let resp = client
        .client
        .get("https://mooc1.chaoxing.com/ananas/job/readv2")
        .query(&params)
        .header("Referer", READ_REFERER)
        .send()
        .await?;

    if resp.status().as_u16() != 200 {
        tracing::error!("阅读任务失败: HTTP {}", resp.status());
        return Ok(StudyResult::Error);
    }

    let json: serde_json::Value = resp.json().await?;
    let (ok, msg) = parse_read_response(&json);
    if ok {
        tracing::info!("阅读任务完成: {}", msg);
        Ok(StudyResult::Success)
    } else {
        tracing::error!("阅读任务平台未确认完成: {}", msg);
        Ok(StudyResult::Error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_read_response_checks_status() {
        assert_eq!(
            parse_read_response(&json!({"status": true, "msg": "已完成"})),
            (true, "已完成".to_string())
        );
        assert_eq!(
            parse_read_response(&json!({"status": false, "msg": "参数错误"})),
            (false, "参数错误".to_string())
        );
        assert_eq!(
            parse_read_response(&json!({"msg": "no status"})),
            (false, "no status".to_string())
        );
    }
}
