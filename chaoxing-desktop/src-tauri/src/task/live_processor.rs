//! 直播任务处理器
//!
//! 对应 Python: api/live_process.py (LiveProcessor)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::api::client::HttpClient;
use crate::api::live;
use crate::error::AppError;
use crate::models::events::TaskEvent;
use crate::models::job::Job;
use crate::models::video::StudyResult;

/// 循环提交直播时长
/// 对应 Python: LiveProcessor.run_live()
pub async fn run_live(
    client: &HttpClient,
    job: &Job,
    course_id: &str,
    clazz_id: &str,
    knowledge_id: &str,
    speed: f64,
    event_tx: Option<&mpsc::UnboundedSender<TaskEvent>>,
    is_running: &Arc<AtomicBool>,
    is_paused: &Arc<AtomicBool>,
) -> Result<StudyResult, AppError> {
    let user_id = client.get_uid().unwrap_or_default();
    let live_name = job
        .property
        .get("title")
        .and_then(|v| v.as_str())
        .or_else(|| job.property.get("name").and_then(|v| v.as_str()))
        .unwrap_or("未知直播");

    // 先建立直播与课程任务点的关联（对齐官网 modules/live/index.html setLiveANDCourseRelation）
    let _ = live::set_live_course_relation(client, job, course_id, knowledge_id).await;

    // 获取直播状态
    let status =
        live::get_live_status(client, job, course_id, clazz_id, knowledge_id, &user_id).await?;

    let duration_secs = status
        .as_ref()
        .and_then(|s| s.get("temp"))
        .and_then(|t| t.get("data"))
        .and_then(|d| d.get("duration"))
        .and_then(|d| d.as_u64())
        .unwrap_or(30 * 60); // 默认 30 分钟

    // 根据倍速调整时长，向上取整为分钟；至少 1 分钟，避免 duration_secs=0 时秒过却看似 Success
    let speed = if speed <= 0.0 { 1.0 } else { speed };
    let adjusted = duration_secs as f64 / speed;
    let total_minutes = (((adjusted as u64) + 59) / 60).max(1);

    tracing::info!(
        "开始刷取直播 '{}'，总时长 {} 分钟（已根据倍速调整）",
        live_name,
        total_minutes
    );

    let mut success_count: u64 = 0;

    // 循环提交（每分钟一次）
    for i in 0..total_minutes {
        if !is_running.load(Ordering::SeqCst) {
            tracing::info!("直播任务已取消: {}", live_name);
            return Ok(StudyResult::Cancelled);
        }

        while is_paused.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if !is_running.load(Ordering::SeqCst) {
                tracing::info!("直播任务已取消: {}", live_name);
                return Ok(StudyResult::Cancelled);
            }
        }

        tracing::info!(
            "直播 '{}' 已观看 {}/{} 分钟",
            live_name,
            i + 1,
            total_minutes
        );

        // 推送进度事件
        if let Some(tx) = event_tx {
            let _ = tx.send(TaskEvent::LiveProgress {
                course_id: course_id.to_string(),
                job_id: job.jobid.clone(),
                job_name: live_name.to_string(),
                current_minute: (i + 1) as u32,
                total_minutes: total_minutes as u32,
            });
        }

        // 首次上报使用 isStart=1，后续心跳使用 isStart=0
        let is_start = i == 0;
        let first = live::submit_live_time(client, job, course_id, &user_id, is_start).await;
        let success = match first {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!("第 {} 分钟时长提交失败，5s 后重试", i + 1);
                tokio::time::sleep(Duration::from_secs(5)).await;
                match live::submit_live_time(client, job, course_id, &user_id, is_start).await {
                    Ok(ok) => {
                        if !ok {
                            tracing::warn!("第 {} 分钟时长重试仍失败", i + 1);
                        }
                        ok
                    }
                    Err(e) => {
                        tracing::warn!("第 {} 分钟时长重试异常: {}", i + 1, e);
                        false
                    }
                }
            }
            Err(e) => {
                tracing::warn!("第 {} 分钟时长提交异常: {}，5s 后重试", i + 1, e);
                tokio::time::sleep(Duration::from_secs(5)).await;
                match live::submit_live_time(client, job, course_id, &user_id, is_start).await {
                    Ok(ok) => {
                        if !ok {
                            tracing::warn!("第 {} 分钟时长重试仍失败", i + 1);
                        }
                        ok
                    }
                    Err(e2) => {
                        tracing::warn!("第 {} 分钟时长重试异常: {}", i + 1, e2);
                        false
                    }
                }
            }
        };
        if success {
            success_count += 1;
        } else {
            tracing::warn!("直播 '{}' 第 {} 分钟时长未能成功提交", live_name, i + 1);
        }

        // 可中断休眠（每秒响应暂停与取消），避免最后一次或中途取消卡住 59s
        if i + 1 < total_minutes {
            let sleep_secs = (59.0 / speed.max(0.1)).round().max(1.0) as u64;
            for _ in 0..sleep_secs {
                if !is_running.load(Ordering::SeqCst) {
                    tracing::info!("直播任务已取消: {}", live_name);
                    return Ok(StudyResult::Cancelled);
                }
                while is_paused.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if !is_running.load(Ordering::SeqCst) {
                        tracing::info!("直播任务已取消: {}", live_name);
                        return Ok(StudyResult::Cancelled);
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    if success_count == 0 {
        tracing::error!("直播 '{}' 全部时长上报均失败，标记任务失败", live_name);
        return Ok(StudyResult::Error);
    }

    tracing::info!(
        "直播 '{}' 时长刷取完成（成功上报 {}/{} 次）",
        live_name,
        success_count,
        total_minutes
    );
    Ok(StudyResult::Success)
}
