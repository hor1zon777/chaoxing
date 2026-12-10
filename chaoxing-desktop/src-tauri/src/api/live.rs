//! 直播任务 API
//!
//! 对应 Python: api/live.py (Live 类)

use crate::api::client::HttpClient;
use crate::error::AppError;
use crate::models::job::Job;

const LIVE_REFERER: &str =
    "https://mooc1.chaoxing.com/ananas/modules/live/index.html?v=2022-1214-1139";

/// 安全从 job.property 提取字符串或数字型字段
fn prop_str_or_number(job: &Job, key: &str) -> String {
    match job.property.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// 解析直播任务关联的 jobid（优先 property._jobid，回退顶层 job.jobid）
fn resolve_live_jobid(job: &Job) -> String {
    let prop_id = prop_str_or_number(job, "_jobid");
    if !prop_id.is_empty() {
        prop_id
    } else {
        job.jobid.clone()
    }
}

/// 绑定直播与课程任务点关系（对齐官网 modules/live/index.html setLiveANDCourseRelation）
pub async fn set_live_course_relation(
    client: &HttpClient,
    job: &Job,
    course_id: &str,
    knowledge_id: &str,
) -> Result<bool, AppError> {
    let jobid = resolve_live_jobid(job);
    if jobid.is_empty() || knowledge_id.is_empty() || course_id.is_empty() {
        return Ok(false);
    }

    let params = [
        ("courseid", course_id),
        ("knowledgeid", knowledge_id),
        ("ut", "s"),
        ("jobid", jobid.as_str()),
        ("aid", job.aid.as_str()),
    ];

    let resp = client
        .client
        .get("https://mooc1.chaoxing.com/mooc-ans/live/relation")
        .query(&params)
        .header("Referer", LIVE_REFERER)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?;

    if resp.status().is_success() {
        let text = resp.text().await.unwrap_or_default();
        tracing::debug!("直播课程关联响应: {}", text);
        Ok(true)
    } else {
        tracing::warn!("直播课程关联失败: HTTP {}", resp.status());
        Ok(false)
    }
}

/// 获取直播状态（含总时长）
/// 对应 Python: Live.get_status()
pub async fn get_live_status(
    client: &HttpClient,
    job: &Job,
    course_id: &str,
    clazz_id: &str,
    knowledge_id: &str,
    user_id: &str,
) -> Result<Option<serde_json::Value>, AppError> {
    let live_id = {
        let from_prop = prop_str_or_number(job, "liveId");
        if !from_prop.is_empty() {
            from_prop
        } else {
            job.live_id.clone().unwrap_or_default()
        }
    };
    let jobid = resolve_live_jobid(job);

    if live_id.is_empty() || user_id.is_empty() || clazz_id.is_empty() || knowledge_id.is_empty()
    {
        tracing::error!("缺少直播状态查询必要参数");
        return Ok(None);
    }

    let params = [
        ("liveid", live_id.as_str()),
        ("userid", user_id),
        ("clazzid", clazz_id),
        ("knowledgeid", knowledge_id),
        ("courseid", course_id),
        ("jobid", jobid.as_str()),
        ("ut", "s"),
    ];

    let resp = client
        .client
        .get("https://mooc1.chaoxing.com/ananas/live/liveinfo")
        .query(&params)
        .header("Referer", LIVE_REFERER)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?;

    if resp.status().is_success() {
        let json: serde_json::Value = resp.json().await?;
        Ok(Some(json))
    } else {
        tracing::error!("获取直播状态失败: {}", resp.status());
        Ok(None)
    }
}

/// 提交直播观看时长
/// 对应 Python: Live.do_finish()
pub async fn submit_live_time(
    client: &HttpClient,
    job: &Job,
    course_id: &str,
    user_id: &str,
    is_start: bool,
) -> Result<bool, AppError> {
    let stream_name = {
        let from_prop = prop_str_or_number(job, "streamName");
        if !from_prop.is_empty() {
            from_prop
        } else {
            job.stream_name.clone().unwrap_or_default()
        }
    };
    let vdoid = prop_str_or_number(job, "vdoid");

    if stream_name.is_empty() || vdoid.is_empty() || user_id.is_empty() {
        tracing::error!("缺少直播必要参数，无法提交时长");
        return Ok(false);
    }

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string();
    let is_start_flag = if is_start { "1" } else { "0" };

    let params = [
        ("streamName", stream_name.as_str()),
        ("vdoid", vdoid.as_str()),
        ("userId", user_id),
        ("isStart", is_start_flag),
        ("t", timestamp.as_str()),
        ("courseId", course_id),
    ];

    let resp = client
        .client
        .get("https://zhibo.chaoxing.com/saveTimePc")
        .query(&params)
        .header("Referer", LIVE_REFERER)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?;

    if resp.status().is_success() {
        let text = resp.text().await?;
        let success = text.trim() == "@success";
        tracing::debug!("直播时长提交响应: {}", text);
        Ok(success)
    } else {
        tracing::error!("提交直播时长失败: {}", resp.status());
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::job::JobType;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn test_live_numeric_properties_and_jobid_fallback() {
        let mut prop = HashMap::new();
        prop.insert("liveId".to_string(), json!(123456));
        prop.insert("vdoid".to_string(), json!(987654));
        let job = Job {
            job_type: JobType::Live,
            jobid: "live-job-1".to_string(),
            is_completed: false,
            name: "测试直播".to_string(),
            otherinfo: String::new(),
            mid: String::new(),
            objectid: String::new(),
            aid: "111".to_string(),
            jtoken: String::new(),
            enc: String::new(),
            play_time: 0,
            rt: String::new(),
            att_duration: String::new(),
            att_duration_enc: String::new(),
            video_face_capture_enc: String::new(),
            property: prop,
            live_id: None,
            stream_name: None,
        };

        assert_eq!(prop_str_or_number(&job, "liveId"), "123456");
        assert_eq!(prop_str_or_number(&job, "vdoid"), "987654");
        assert_eq!(resolve_live_jobid(&job), "live-job-1");
    }
}
