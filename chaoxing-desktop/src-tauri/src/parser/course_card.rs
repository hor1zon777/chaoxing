//! 任务点列表解析 (course card / mArg)
//!
//! 精确复刻 Python decode.py 中 decode_course_card() 的逻辑，
//! 从页面内嵌 JavaScript 中提取 mArg JSON，解析出各种类型的任务。

use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::error::AppError;
use crate::models::job::{Job, JobInfo, JobType};

/// 缓存编译后的正则
static MARG_RE: OnceLock<Regex> = OnceLock::new();

fn marg_re() -> &'static Regex {
    MARG_RE.get_or_init(|| Regex::new(r"(?s)mArg\s*=\s*\{(.*?)\};").unwrap())
}

/// 解析任务点列表页面，提取任务列表和任务信息
///
/// 精确对应 Python decode_course_card() 的行为：
/// - 检查 "章节未开放"
/// - 从 HTML 中正则提取 mArg JSON 数据（先去空格再匹配）
/// - 解析 defaults 为 JobInfo
/// - 解析 attachments 为 Job 列表
///
/// 返回 (任务列表, 任务信息)
pub fn parse_course_card(html_text: &str) -> Result<(Vec<Job>, JobInfo), AppError> {
    // 检查章节是否未开放
    if html_text.contains("章节未开放") {
        return Ok((Vec::new(), JobInfo { not_open: true, ..Default::default() }));
    }

    // 正则提取 mArg JSON（正则已支持空格，不再需要去空格）
    let caps = match marg_re().captures(html_text) {
        Some(c) => c,
        None => return Ok((Vec::new(), JobInfo::default())),
    };

    let json_str = format!("{{{}}}", &caps[1]);
    let cards_data: Value = serde_json::from_str(&json_str)
        .map_err(|e| AppError::Parse(format!("mArg JSON 解析失败: {}", e)))?;

    if cards_data.is_null() {
        return Ok((Vec::new(), JobInfo::default()));
    }

    // 提取任务基本信息 (defaults)
    let job_info = extract_job_info(&cards_data);

    // 处理所有附件任务
    let attachments = cards_data
        .get("attachments")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let job_list = process_attachment_cards(&attachments);

    Ok((job_list, job_info))
}

/// 从卡片数据中提取任务基本信息 (defaults)
fn extract_job_info(cards_data: &Value) -> JobInfo {
    let defaults = match cards_data.get("defaults") {
        Some(d) if !d.is_null() => d,
        _ => return JobInfo::default(),
    };

    JobInfo {
        ktoken: json_str(defaults, "ktoken"),
        mt_enc: json_str(defaults, "mtEnc"),
        report_time_interval: defaults
            .get("reportTimeInterval")
            .and_then(|v| v.as_u64())
            .unwrap_or(60) as u32,
        defenc: json_str(defaults, "defenc"),
        cardid: json_str(defaults, "cardid"),
        cpi: json_str(defaults, "cpi"),
        qnenc: json_str(defaults, "qnenc"),
        knowledgeid: json_str(defaults, "knowledgeid"),
        not_open: false,
    }
}

/// 按超星官网 ueditor.parse.js 与 modules/{work,innerbook,video,pdf}/index.html 的判定规则
/// 对单个附件卡片进行任务点归属与完成状态判定
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardTaskState {
    /// 非任务点附件（无 `job: true` 且无顶层 `jobid`，官网不渲染 `ans-job-icon`）
    NotATask,
    /// 待完成任务点（官网橙灯）
    Pending,
    /// 已完成任务点（官网绿灯 `ans-job-finished`）
    Completed,
}

fn is_card_job_active(card: &Value) -> bool {
    match card.get("job") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

fn classify_card_task_state(card: &Value) -> CardTaskState {
    let card_type = json_str(card, "type").to_lowercase();
    let is_passed = card
        .get("isPassed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 1. 阅读任务：官网通过 isPassed 或 property.read 判定完成
    if card_type == "read" {
        let read_done = card
            .get("property")
            .and_then(|p| p.get("read"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        return if is_passed || read_done {
            CardTaskState::Completed
        } else {
            CardTaskState::Pending
        };
    }

    // 2. 其余任务点（video / workid / document / live）遵循官网绿灯规则：
    //    - `job == true`：仍为待完成任务点（若显式 `isPassed == true` 则按已完成处理）
    //    - `job != true` 且存在顶层 `jobid`：官网 `m.jobid && !m.job => greenligth()`，为已完成任务点
    //      （注意：作业/文档完成后服务端通常仅移除 `job` 字段而不返回 `isPassed`）
    //    - 既无 `job == true` 又无顶层 `jobid`：官网不展示任务点圆点，属于普通非任务点附件
    let is_active_job = is_card_job_active(card);
    let has_top_jobid = !json_str_or_number(card, "jobid").is_empty();

    if is_active_job {
        if is_passed {
            CardTaskState::Completed
        } else {
            CardTaskState::Pending
        }
    } else if has_top_jobid {
        CardTaskState::Completed
    } else {
        CardTaskState::NotATask
    }
}

/// 处理所有附件任务卡片
fn process_attachment_cards(cards: &[Value]) -> Vec<Job> {
    let mut job_list = Vec::new();

    for card in cards {
        let is_completed = match classify_card_task_state(card) {
            CardTaskState::NotATask => continue,
            CardTaskState::Pending => false,
            CardTaskState::Completed => true,
        };

        // 清理 otherInfo 字段中的无效参数（保留第一个 & 之前的部分）
        let other_info = card
            .get("otherInfo")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .split('&')
            .next()
            .unwrap_or("")
            .to_string();

        // 多维度判断任务类型
        let card_type = json_str(card, "type").to_lowercase();
        let property = card.get("property").cloned().unwrap_or(Value::Null);
        let prop_type = json_str(&property, "type").to_lowercase();
        let resource_type = json_str(&property, "resourceType").to_lowercase();

        if card_type == "read" {
            if let Some(read_job) = process_read_task(card, is_completed) {
                job_list.push(read_job);
            }
            continue;
        }

        // 直播任务特征
        let is_live = card_type.contains("live")
            || prop_type.contains("live")
            || resource_type.contains("live")
            || card_type.contains("livestream")
            || property.get("liveId").is_some_and(|v| !v.is_null())
            || property.get("streamName").is_some_and(|v| !v.is_null())
            || property.get("vdoid").is_some_and(|v| !v.is_null());

        if is_live {
            if let Some(job) = process_live_task(card, &other_info, is_completed) {
                job_list.push(job);
            }
        } else if card_type == "video" {
            if let Some(job) = process_video_task(card, &other_info, is_completed) {
                job_list.push(job);
            }
        } else if card_type == "document" {
            job_list.push(process_document_task(card, &other_info, is_completed));
        } else if card_type == "workid" {
            job_list.push(process_work_task(card, &other_info, is_completed));
        }
        // 未知类型静默跳过
    }

    job_list
}

/// 处理阅读类型任务
fn process_read_task(card: &Value, is_completed: bool) -> Option<Job> {
    let card_type = json_str(card, "type");
    if card_type != "read" {
        return None;
    }

    let property = card.get("property").cloned().unwrap_or(Value::Null);
    let read_completed = property.get("read").and_then(|v| v.as_bool()).unwrap_or(false);

    Some(Job {
        job_type: JobType::Read,
        jobid: json_str_or_number(card, "jobid"),
        is_completed: is_completed || read_completed,
        name: json_str(&property, "title"),
        otherinfo: json_str(card, "otherInfo"),
        mid: json_str(card, "mid"),
        objectid: String::new(),
        aid: json_str(card, "aid"),
        jtoken: json_str(card, "jtoken"),
        enc: json_str(card, "enc"),
        play_time: 0,
        rt: String::new(),
        att_duration: String::new(),
        att_duration_enc: String::new(),
        video_face_capture_enc: String::new(),
        property: HashMap::new(),
        live_id: None,
        stream_name: None,
    })
}

/// 处理直播类型任务
fn process_live_task(card: &Value, other_info: &str, is_completed: bool) -> Option<Job> {
    let property = card.get("property").cloned().unwrap_or(Value::Null);
    let prop_map = value_to_map(&property);

    let name = if !json_str(&property, "title").is_empty() {
        json_str(&property, "title")
    } else {
        json_str(&property, "name")
    };

    let jobid = if !json_str_or_number(card, "jobid").is_empty() {
        json_str_or_number(card, "jobid")
    } else {
        json_str_or_number(card, "id")
    };

    Some(Job {
        job_type: JobType::Live,
        jobid,
        is_completed,
        name,
        otherinfo: other_info.to_string(),
        mid: json_str_or_number(card, "mid"),
        objectid: json_str(card, "objectId"),
        aid: json_str_or_number(card, "aid"),
        jtoken: String::new(),
        enc: String::new(),
        play_time: 0,
        rt: String::new(),
        att_duration: String::new(),
        att_duration_enc: String::new(),
        video_face_capture_enc: String::new(),
        property: prop_map,
        live_id: {
            let id = json_str_or_number(&property, "liveId");
            if id.is_empty() { None } else { Some(id) }
        },
        stream_name: {
            let s = json_str_or_number(&property, "streamName");
            if s.is_empty() { None } else { Some(s) }
        },
    })
}

/// 处理视频类型任务
fn process_video_task(card: &Value, other_info: &str, is_completed: bool) -> Option<Job> {
    // mid 是必须字段，如果不存在则跳过（转码失败的视频）
    let mid = json_str(card, "mid");
    if mid.is_empty() {
        return None;
    }

    let property = card.get("property").cloned().unwrap_or(Value::Null);

    Some(Job {
        job_type: JobType::Video,
        jobid: json_str_or_number(card, "jobid"),
        is_completed,
        name: json_str(&property, "name"),
        otherinfo: other_info.to_string(),
        mid,
        objectid: json_str(card, "objectId"),
        aid: json_str(card, "aid"),
        jtoken: String::new(),
        enc: String::new(),
        play_time: card.get("playTime").and_then(|v| v.as_u64()).unwrap_or(0),
        rt: json_str_or_number(&property, "rt"),
        att_duration: json_str_or_number(card, "attDuration"),
        att_duration_enc: json_str(card, "attDurationEnc"),
        video_face_capture_enc: json_str(card, "videoFaceCaptureEnc"),
        property: HashMap::new(),
        live_id: None,
        stream_name: None,
    })
}

/// 处理文档类型任务
fn process_document_task(card: &Value, other_info: &str, is_completed: bool) -> Job {
    let property = card.get("property").cloned().unwrap_or(Value::Null);
    let mut prop_map = HashMap::new();
    let micro_topic_id = json_str_or_number(card, "microTopicId");
    if !micro_topic_id.is_empty() {
        prop_map.insert("microTopicId".to_string(), Value::String(micro_topic_id));
    }
    let name = if !json_str(&property, "name").is_empty() {
        json_str(&property, "name")
    } else {
        json_str(&property, "title")
    };

    Job {
        job_type: JobType::Document,
        jobid: json_str_or_number(card, "jobid"),
        is_completed,
        name,
        otherinfo: other_info.to_string(),
        mid: json_str_or_number(card, "mid"),
        objectid: json_str(&property, "objectid"),
        aid: json_str_or_number(card, "aid"),
        jtoken: json_str(card, "jtoken"),
        enc: json_str(card, "enc"),
        play_time: 0,
        rt: String::new(),
        att_duration: String::new(),
        att_duration_enc: String::new(),
        video_face_capture_enc: String::new(),
        property: prop_map,
        live_id: None,
        stream_name: None,
    }
}

/// 处理作业类型任务
fn process_work_task(card: &Value, other_info: &str, is_completed: bool) -> Job {
    let property = card.get("property").cloned().unwrap_or(Value::Null);
    let name = if !json_str(&property, "title").is_empty() {
        json_str(&property, "title")
    } else {
        "章节检测".to_string()
    };

    // 作业ID通常在 card["jobid"]，但部分课程（无 job 字段的卡片）藏在 property 中：
    // _jobid = "work-<workid>"，workid 为纯ID。优先用带 work- 前缀的 _jobid。
    let jobid = [
        json_str_or_number(card, "jobid"),
        json_str_or_number(&property, "_jobid"),
        json_str_or_number(&property, "workid"),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();

    Job {
        job_type: JobType::Work,
        jobid,
        is_completed,
        name,
        otherinfo: other_info.to_string(),
        mid: json_str(card, "mid"),
        objectid: String::new(),
        aid: json_str(card, "aid"),
        jtoken: String::new(),
        enc: json_str(card, "enc"),
        play_time: 0,
        rt: String::new(),
        att_duration: String::new(),
        att_duration_enc: String::new(),
        video_face_capture_enc: String::new(),
        property: HashMap::new(),
        live_id: None,
        stream_name: None,
    }
}

// ---- 辅助函数 ----

/// 从 JSON Value 中安全提取字符串
fn json_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// 从 JSON Value 中提取字符串，若字段为数字则转为字符串
fn json_str_or_number(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// 将 JSON Value 对象转为 HashMap<String, Value>
fn value_to_map(value: &Value) -> HashMap<String, Value> {
    match value.as_object() {
        Some(obj) => obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        None => HashMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_not_open() {
        let html = "<html><body>章节未开放</body></html>";
        let (jobs, info) = parse_course_card(html).unwrap();
        assert!(jobs.is_empty());
        assert!(info.not_open);
    }

    #[test]
    fn test_parse_no_marg() {
        let html = "<html><body>正常内容但没有mArg</body></html>";
        let (jobs, info) = parse_course_card(html).unwrap();
        assert!(jobs.is_empty());
        assert!(!info.not_open);
    }

    #[test]
    fn test_parse_video_task() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"video","jobid":"job001","mid":"mid001","objectId":"obj001","aid":"aid001","otherInfo":"info001&extra","playTime":120,"attDuration":"600","attDurationEnc":"enc001","videoFaceCaptureEnc":"vfc001","job":true,"property":{"name":"测试视频","rt":"0.9"}}],"defaults":{"ktoken":"kt001","mtEnc":"mt001","reportTimeInterval":60,"defenc":"de001","cardid":"card001","cpi":"cpi001","qnenc":"qn001","knowledgeid":"kn001"}};
        </script>
        "#;

        let (jobs, info) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Video);
        assert_eq!(jobs[0].jobid, "job001");
        assert_eq!(jobs[0].mid, "mid001");
        assert_eq!(jobs[0].name, "测试视频");
        assert_eq!(jobs[0].otherinfo, "info001"); // & 后截断
        assert_eq!(jobs[0].play_time, 120);
        assert_eq!(jobs[0].att_duration, "600");

        assert_eq!(info.ktoken, "kt001");
        assert_eq!(info.mt_enc, "mt001");
        assert_eq!(info.report_time_interval, 60);
        assert_eq!(info.knowledgeid, "kn001");
    }

    #[test]
    fn test_keep_passed_task_with_completed_flag() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"video","jobid":"j1","mid":"m1","job":true,"isPassed":true,"property":{"name":"已完成"}}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].is_completed);
    }

    #[test]
    fn test_parse_work_task() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"workid","jobid":"w001","mid":"m001","aid":"a001","otherInfo":"winfo","enc":"wenc","job":true}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Work);
        assert_eq!(jobs[0].jobid, "w001");
        assert_eq!(jobs[0].enc, "wenc");
    }

    #[test]
    fn test_parse_live_task() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"live","jobid":"l001","mid":"m001","objectId":"o001","aid":"a001","otherInfo":"linfo","job":true,"property":{"title":"直播课","liveId":"live001","streamName":"stream001"}}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Live);
        assert_eq!(jobs[0].name, "直播课");
        assert_eq!(jobs[0].live_id, Some("live001".to_string()));
        assert_eq!(jobs[0].stream_name, Some("stream001".to_string()));
    }

    #[test]
    fn test_parse_document_task() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"document","jobid":"d001","mid":"m001","aid":"a001","otherInfo":"dinfo","jtoken":"jt001","enc":"de001","job":true,"property":{"objectid":"pobj001"}}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Document);
        assert_eq!(jobs[0].objectid, "pobj001");
        assert_eq!(jobs[0].jtoken, "jt001");
    }

    #[test]
    fn test_parse_read_task() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"read","jobid":"r001","mid":"m001","aid":"a001","otherInfo":"rinfo","jtoken":"jt001","enc":"re001","property":{"title":"阅读材料","read":false,"id":"rid001"}}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Read);
        assert_eq!(jobs[0].name, "阅读材料");
    }

    #[test]
    fn test_official_completion_completed_video_and_work_without_job_field() {
        // 复刻真实抓包 1.1 章节：
        // - 视频完成后移除 job 并设置 isPassed: true，保留顶层 jobid
        // - 作业完成后移除 job 且不返回 isPassed，保留顶层 jobid
        let html = r#"
        <script>
        mArg = {"attachments":[
            {"type":"video","jobid":"1404350242538","mid":"m1","objectId":"o1","aid":"a1","otherInfo":"info1","isPassed":true,"property":{"name":"TS002A1-71A1.mp4"}},
            {"type":"workid","jobid":"work-d4492116","mid":"m2","aid":"a2","otherInfo":"info2","enc":"e2","property":{"title":"手法的突破","_jobid":"work-d4492116","workid":"d4492116"}}
        ],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].job_type, JobType::Video);
        assert!(jobs[0].is_completed);
        assert_eq!(jobs[1].job_type, JobType::Work);
        assert_eq!(jobs[1].jobid, "work-d4492116");
        assert!(jobs[1].is_completed);
    }

    #[test]
    fn test_official_non_task_attachment_without_job_and_jobid_is_ignored() {
        // 既无 job: true 又无顶层 jobid 的附件在官网无任务点圆点，不应作为任务点展示
        let html = r#"
        <script>
        mArg = {"attachments":[
            {"type":"workid","mid":"m002","aid":"a002","otherInfo":"winfo&extra","enc":"wenc2","property":{"title":"非任务点练习","_jobid":"work-9988","workid":"9988"}},
            {"type":"video","mid":"m003","objectId":"o003","property":{"name":"参考视频.mp4"}},
            {"type":"document","mid":"m004","property":{"objectid":"doc1","name":"参考讲义.pdf"}}
        ],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert!(jobs.is_empty());
    }

    #[test]
    fn test_official_completed_document_with_jobid_and_false_job() {
        let html = r#"
        <script>
        mArg = {"attachments":[
            {"type":"document","jobid":"doc-1","job":false,"mid":"m1","property":{"objectid":"o1"}}
        ],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Document);
        assert!(jobs[0].is_completed);
    }

    #[test]
    fn test_keep_already_read_with_completed_flag() {
        let html = r#"
        <script>
        mArg = {"attachments":[{"type":"read","jobid":"r001","mid":"m001","property":{"title":"已读","read":true}}],"defaults":{}};
        </script>
        "#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].job_type, JobType::Read);
        assert!(jobs[0].is_completed);
    }

    #[test]
    fn test_video_numeric_att_duration_and_rt_preserved() {
        let html = r#"<html><script>
        mArg = {"attachments":[{
            "job": true,
            "jobid": "1404350255756",
            "type": "video",
            "mid": "11640183332031404350255411",
            "objectId": "53b377f5a31069a533d7bb8a",
            "otherInfo": "nodeId_1252611274-cpi_509356535-rt_d-ds_0-ff_1&courseId=267431286",
            "attDuration": 1794,
            "attDurationEnc": "4d491f9c568bb33ff0f72c7151d854c9",
            "videoFaceCaptureEnc": "827474fa40982d6424be55c3ec5ae80a",
            "property": {"name": "TS002A1-71A2.mp4", "rt": 0.9}
        }],"defaults":{"knowledgeid":1252611274}};
        </script></html>"#;

        let (jobs, _) = parse_course_card(html).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].att_duration, "1794");
        assert_eq!(jobs[0].att_duration_enc, "4d491f9c568bb33ff0f72c7151d854c9");
        assert_eq!(jobs[0].rt, "0.9");
    }
}
