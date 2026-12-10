//! 视频/音频任务 API
//!
//! 精确复刻 Python base.py study_video() 和 video_progress_log()
//!
//! 关键逻辑：
//! - 获取视频信息后先尝试直接完成（上报当前进度 + 上报满进度）
//! - 未通过时进入模拟播放循环：每 30-90 秒随机间隔上报一次
//! - 进度计算使用真实时间差 * speed
//! - enc 签名用 get_video_enc()
//! - rt 参数：优先从 job.rt 获取，其次从 otherinfo 正则匹配
//! - 403 处理：刷新视频状态并重试，最多 2 次

use std::sync::OnceLock;
use std::time::Duration;

use rand::Rng;
use regex::Regex;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::api::client::HttpClient;
use crate::api::course_card;
use crate::crypto::enc::get_video_enc;
use crate::error::AppError;
use crate::models::events::TaskEvent;
use crate::models::job::{Job, JobInfo};
use crate::models::video::StudyResult;

/// 循环中每次 sleep 的间隔秒数
const LOOP_INTERVAL: f64 = 1.0;

/// 模拟播放循环的最大运行时间（秒），防止服务器永不返回 isPassed 时无限循环
const MAX_PLAY_LOOP_SECONDS: u64 = 7200;

/// 超星官方 videojs-ext.min.js 的 isdrag 事件枚举：
/// - 0: playing（正常播放心跳）
/// - 3: play（开始播放）
/// - 4: ended（播放结束 / 完成判定）
const ISDRAG_PLAYING: u8 = 0;
const ISDRAG_PLAY: u8 = 3;
const ISDRAG_ENDED: u8 = 4;

/// 计算实际生效倍速：当视频带有 `-ds_0`（禁止倍速）标记时自动降为 1.0x，
/// 避免进度条提前到达 100% 后仍因平台真实时长校验而长时间等待或触发防跳限制
fn resolve_effective_speed(speed: f64, otherinfo: &str) -> f64 {
    let base = if speed.is_finite() && speed > 0.0 {
        speed
    } else {
        1.0
    };
    if otherinfo.contains("-ds_0") && base > 1.0 {
        1.0
    } else {
        base
    }
}

/// 计算视频上报时的 isdrag 值（对齐官方 videojs-ext.min.js）
fn resolve_isdrag(playing_time: u64, duration: u64, is_initial_start: bool) -> u8 {
    if duration > 0 && playing_time >= duration {
        ISDRAG_ENDED
    } else if is_initial_start {
        ISDRAG_PLAY
    } else {
        ISDRAG_PLAYING
    }
}

/// 缓存 rt 正则
static RT_RE: OnceLock<Regex> = OnceLock::new();

fn rt_regex() -> &'static Regex {
    RT_RE.get_or_init(|| Regex::new(r"-rt_([1d])").unwrap())
}

/// 从 job 中解析 rt 参数
///
/// 优先使用 job.rt 字段，其次从 otherinfo 正则匹配 `-rt_([1d])`
/// d -> "0.9", 1 -> "1"
fn resolve_rt(job: &Job) -> String {
    if !job.rt.is_empty() {
        return job.rt.clone();
    }
    rt_regex()
        .captures(&job.otherinfo)
        .map(|caps| {
            let c = caps.get(1).unwrap().as_str();
            if c == "d" {
                "0.9".to_string()
            } else {
                "1".to_string()
            }
        })
        .unwrap_or_default()
}

/// 获取当前毫秒时间戳
fn timestamp_millis() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string()
}

/// 根据媒体类型返回对应的 Referer
fn media_referer(media_type: &str) -> &'static str {
    if media_type == "Video" {
        "https://mooc1.chaoxing.com/ananas/modules/video/index.html?v=2025-0725-1842"
    } else {
        "https://mooc1.chaoxing.com/ananas/modules/audio/index_new.html?v=2025-0725-1842"
    }
}

/// 视频进度上报
///
/// 对应 Python: Chaoxing.video_progress_log()
/// 返回 (is_passed, http_status_code)
#[allow(clippy::too_many_arguments)]
async fn video_progress_log(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    cpi: &str,
    job: &Job,
    _job_info: &JobInfo,
    dtoken: &str,
    duration: u64,
    playing_time: u64,
    media_type: &str,
    isdrag: u8,
) -> Result<(bool, u16), AppError> {
    client.video_rate_limiter.limit_rate().await;

    let delay = rand::thread_rng().gen_range(0.0..2.0);
    tokio::time::sleep(Duration::from_secs_f64(delay)).await;

    let uid = client.get_uid().unwrap_or_default();
    let enc = get_video_enc(clazz_id, &job.jobid, &job.objectid, playing_time, duration, &uid);
    let referer = media_referer(media_type);
    let resolved_rt = resolve_rt(job);
    let url = format!(
        "https://mooc1.chaoxing.com/mooc-ans/multimedia/log/a/{}/{}",
        cpi, dtoken
    );

    let build_params = |rt: Option<&str>| {
        let mut params = vec![
            ("clazzId", clazz_id.to_string()),
            ("playingTime", playing_time.to_string()),
            ("duration", duration.to_string()),
            ("clipTime", format!("0_{}", duration)),
            ("objectId", job.objectid.clone()),
            ("otherInfo", job.otherinfo.clone()),
            ("courseId", course_id.to_string()),
            ("jobid", job.jobid.clone()),
            ("userid", uid.clone()),
            ("isdrag", isdrag.to_string()),
            ("view", "pc".to_string()),
            ("enc", enc.clone()),
            ("dtype", media_type.to_string()),
        ];

        if !job.video_face_capture_enc.is_empty() {
            params.push(("videoFaceCaptureEnc", job.video_face_capture_enc.clone()));
        }
        if !job.att_duration.is_empty() {
            params.push(("attDuration", job.att_duration.clone()));
        }
        if !job.att_duration_enc.is_empty() {
            params.push(("attDurationEnc", job.att_duration_enc.clone()));
        }
        if let Some(value) = rt {
            params.push(("rt", value.to_string()));
            params.push(("_t", timestamp_millis()));
        }

        params
    };

    let try_with_rt = async |rt: Option<&str>| -> Result<(bool, u16), AppError> {
        let resp = client
            .client
            .get(&url)
            .query(&build_params(rt))
            .header("Referer", referer)
            .send()
            .await?;

        let status = resp.status().as_u16();
        if status == 200 {
            let json: serde_json::Value = resp.json().await?;
            let is_passed = json["isPassed"].as_bool().unwrap_or(false);
            Ok((is_passed, 200))
        } else if status == 403 {
            tracing::warn!("视频进度上报返回 403");
            Ok((false, 403))
        } else {
            tracing::error!("视频进度上报未知错误: {}", status);
            Ok((false, status))
        }
    };

    if !resolved_rt.is_empty() {
        return try_with_rt(Some(&resolved_rt)).await;
    }

    for fallback_rt in ["0.9", "1"] {
        let result = try_with_rt(Some(fallback_rt)).await?;
        if result.1 == 200 {
            return Ok(result);
        }
        if result.1 != 403 {
            return Ok(result);
        }
    }

    Ok((false, 403))
}

/// 获取视频状态信息
///
/// 返回 (dtoken, duration) 或 None
async fn fetch_video_info(
    client: &HttpClient,
    object_id: &str,
    fid: &str,
    referer: &str,
) -> Result<Option<(String, u64, serde_json::Value)>, AppError> {
    let info_url = format!(
        "https://mooc1.chaoxing.com/ananas/status/{}?k={}&flag=normal",
        object_id, fid
    );

    let resp = client
        .client
        .get(&info_url)
        .header("Referer", referer)
        .send()
        .await?;

    let video_info: serde_json::Value = resp.json().await?;

    if video_info["status"].as_str() != Some("success") {
        tracing::error!("视频状态异常: {:?}", video_info["status"]);
        return Ok(None);
    }

    let dtoken = video_info["dtoken"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let Some(duration) = video_info.get("duration").and_then(|v| v.as_u64()) else {
        tracing::error!("视频状态缺少 duration 字段");
        return Ok(None);
    };
    if dtoken.is_empty() {
        tracing::error!("视频状态缺少 dtoken 字段");
        return Ok(None);
    }

    Ok(Some((dtoken, duration, video_info)))
}

/// 学习视频任务
///
/// 对应 Python: Chaoxing.study_video()
///
/// 流程：
/// 1. 获取视频信息（dtoken, duration）
/// 2. 先尝试直接完成（上报当前进度 + 满进度）
/// 3. 未通过则进入模拟播放循环
/// 4. 循环中每 30-90 秒上报一次进度
/// 5. 遇到 403 时刷新 dtoken 并重试
pub async fn study_video(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    cpi: &str,
    job: &Job,
    job_info: &JobInfo,
    speed: f64,
    media_type: &str,
    event_tx: Option<&tokio::sync::mpsc::UnboundedSender<TaskEvent>>,
    is_running: &Arc<AtomicBool>,
    is_paused: &Arc<AtomicBool>,
) -> Result<StudyResult, AppError> {
    let fid = client.get_fid().unwrap_or_default();
    let referer = media_referer(media_type);

    // 1. 获取视频信息
    let (dtoken, mut duration, _video_info) =
        match fetch_video_info(client, &job.objectid, &fid, referer).await? {
            Some(info) => info,
            None => return Ok(StudyResult::Error),
        };

    // playTime 在 Python 中是毫秒，转换为秒
    let mut play_time = (job.play_time / 1000).min(duration);
    let mut play_time_f = play_time as f64;

    tracing::info!(
        "开始任务: {}, 总时长: {}s, 已进行: {}s",
        job.name,
        duration,
        play_time
    );

    let effective_speed = resolve_effective_speed(speed, &job.otherinfo);
    if job.otherinfo.contains("-ds_0") && speed > 1.0 {
        tracing::info!(
            "检测到 {} 启用了禁止倍速标记 (ds_0)，自动降速为 1.0x 以匹配平台真实观看时长校验",
            job.name
        );
    }

    // 先推送一次初始视频进度，避免界面空白等待
    if let Some(tx) = event_tx {
        let _ = tx.send(TaskEvent::VideoProgress {
            course_id: course_id.to_string(),
            job_id: job.jobid.clone(),
            job_name: job.name.clone(),
            current_time: play_time,
            total_duration: duration,
        });
    }

    // 2. 先发送开始播放(isdrag=3)并尝试直接完成(isdrag=4)
    let (passed1, _) = video_progress_log(
        client,
        course_id,
        clazz_id,
        cpi,
        job,
        job_info,
        &dtoken,
        duration,
        play_time,
        media_type,
        resolve_isdrag(play_time, duration, true),
    )
    .await?;

    let (passed2, _) = video_progress_log(
        client,
        course_id,
        clazz_id,
        cpi,
        job,
        job_info,
        &dtoken,
        duration,
        duration,
        media_type,
        ISDRAG_ENDED,
    )
    .await?;

    if passed1 || passed2 {
        if let Some(tx) = event_tx {
            let _ = tx.send(TaskEvent::VideoProgress {
                course_id: course_id.to_string(),
                job_id: job.jobid.clone(),
                job_name: job.name.clone(),
                current_time: duration,
                total_duration: duration,
            });
        }
        tracing::info!("任务瞬间完成: {}", job.name);
        return Ok(StudyResult::Success);
    }

    // 3. 进入模拟播放循环
    let mut last_log_time: u64 = play_time;
    let mut wait_time = rand::thread_rng().gen_range(30..=90) as u64;
    let mut forbidden_retry = 0u32;
    let max_forbidden_retry = 2u32;
    let mut end_retry_count = 0u32;
    let mut current_dtoken = dtoken;
    let loop_start = tokio::time::Instant::now();
    let mut last_iter = tokio::time::Instant::now();

    loop {
        // 安全上限：防止服务器永不返回 isPassed 时无限循环
        if loop_start.elapsed().as_secs() > MAX_PLAY_LOOP_SECONDS {
            tracing::warn!("视频播放循环超过安全时限 ({}s)，强制退出: {}", MAX_PLAY_LOOP_SECONDS, job.name);
            return Ok(StudyResult::Error);
        }
        if !is_running.load(Ordering::SeqCst) {
            tracing::info!("视频任务已取消: {}", job.name);
            return Ok(StudyResult::Cancelled);
        }

        if is_paused.load(Ordering::SeqCst) {
            while is_paused.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !is_running.load(Ordering::SeqCst) {
                    tracing::info!("视频任务已取消: {}", job.name);
                    return Ok(StudyResult::Cancelled);
                }
            }
            // 暂停恢复后重置计时基准，避免将暂停时长计入播放时长
            last_iter = tokio::time::Instant::now();
        }

        // 已到达满时长：按官网 ended (isdrag=4) 上报并校验平台完成状态
        if play_time >= duration {
            if let Some(tx) = event_tx {
                let _ = tx.send(TaskEvent::VideoProgress {
                    course_id: course_id.to_string(),
                    job_id: job.jobid.clone(),
                    job_name: job.name.clone(),
                    current_time: duration,
                    total_duration: duration,
                });
            }

            let (passed, status) = video_progress_log(
                client,
                course_id,
                clazz_id,
                cpi,
                job,
                job_info,
                &current_dtoken,
                duration,
                duration,
                media_type,
                ISDRAG_ENDED,
            )
            .await?;

            if passed {
                tracing::info!("任务完成: {}", job.name);
                return Ok(StudyResult::Success);
            }

            if status == 403 {
                if forbidden_retry >= max_forbidden_retry {
                    tracing::warn!("403 重试上限，跳过任务");
                    return Ok(StudyResult::Forbidden);
                }
                forbidden_retry += 1;
                tracing::warn!("出现 403，尝试恢复 (第 {} 次)", forbidden_retry);

                let retry_delay = rand::thread_rng().gen_range(2.0..4.0);
                tokio::time::sleep(Duration::from_secs_f64(retry_delay)).await;

                if let Ok(Some((new_dtoken, new_duration, refreshed_meta))) =
                    fetch_video_info(client, &job.objectid, &fid, referer).await
                {
                    current_dtoken = new_dtoken;
                    duration = new_duration;
                    if let Some(refreshed_play) = refreshed_meta.get("playTime").and_then(|v| v.as_u64()) {
                        play_time = (refreshed_play / 1000).min(duration);
                        play_time_f = play_time as f64;
                        last_log_time = play_time;
                    }
                    last_iter = tokio::time::Instant::now();
                    continue;
                } else {
                    tracing::error!("会话恢复失败，刷新后的视频元数据缺少必要字段 (dtoken, duration)");
                    return Ok(StudyResult::Error);
                }
            } else if status != 200 {
                return Ok(StudyResult::Error);
            }

            end_retry_count += 1;

            // 定期刷新 dtoken 并通过章节卡片交叉校验是否已通过（防止日志接口延迟或防跳进度卡滞）
            if end_retry_count % 3 == 0 {
                if let Ok(Some((new_dtoken, new_duration, _))) =
                    fetch_video_info(client, &job.objectid, &fid, referer).await
                {
                    current_dtoken = new_dtoken;
                    duration = new_duration;
                }

                if !job_info.knowledgeid.is_empty() {
                    if let Ok((refreshed_jobs, _)) = course_card::get_job_list(
                        client,
                        course_id,
                        clazz_id,
                        &job_info.knowledgeid,
                        cpi,
                    )
                    .await
                    {
                        if let Some(matched) = refreshed_jobs.iter().find(|j| j.jobid == job.jobid) {
                            if matched.is_completed {
                                tracing::info!("平台已确认视频任务完成: {}", job.name);
                                return Ok(StudyResult::Success);
                            }
                            let server_play_time = matched.play_time / 1000;
                            if server_play_time + 120 < duration {
                                let bridge_time = (server_play_time + 60).min(duration);
                                tracing::info!(
                                    "检测到平台记录进度滞后 ({}/{}s)，发送过渡心跳 {}s: {}",
                                    server_play_time,
                                    duration,
                                    bridge_time,
                                    job.name
                                );
                                let _ = video_progress_log(
                                    client,
                                    course_id,
                                    clazz_id,
                                    cpi,
                                    job,
                                    job_info,
                                    &current_dtoken,
                                    duration,
                                    bridge_time,
                                    media_type,
                                    ISDRAG_PLAYING,
                                )
                                .await;
                            }
                        }
                    }
                }
            }

            if end_retry_count == 1 || end_retry_count % 3 == 0 {
                tracing::info!(
                    "视频进度已达 100%，等待平台确认完成: {} (已运行 {}s，第 {} 次校验)",
                    job.name,
                    loop_start.elapsed().as_secs(),
                    end_retry_count
                );
            }

            // 服务器尚未确认完成，等待后重试
            let retry_delay = rand::thread_rng().gen_range(10u64..=20);
            for _ in 0..retry_delay {
                if !is_running.load(Ordering::SeqCst) {
                    tracing::info!("视频任务已取消: {}", job.name);
                    return Ok(StudyResult::Cancelled);
                }
                while is_paused.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if !is_running.load(Ordering::SeqCst) {
                        tracing::info!("视频任务已取消: {}", job.name);
                        return Ok(StudyResult::Cancelled);
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            continue;
        }

        // 到达上报间隔（正常播放心跳使用 isdrag=0）
        if play_time.saturating_sub(last_log_time) >= wait_time {
            let (passed, status) = video_progress_log(
                client,
                course_id,
                clazz_id,
                cpi,
                job,
                job_info,
                &current_dtoken,
                duration,
                play_time,
                media_type,
                resolve_isdrag(play_time, duration, false),
            )
            .await?;

            if passed {
                if let Some(tx) = event_tx {
                    let _ = tx.send(TaskEvent::VideoProgress {
                        course_id: course_id.to_string(),
                        job_id: job.jobid.clone(),
                        job_name: job.name.clone(),
                        current_time: duration,
                        total_duration: duration,
                    });
                }
                tracing::info!("任务完成: {}", job.name);
                return Ok(StudyResult::Success);
            }

            if status == 403 {
                if forbidden_retry >= max_forbidden_retry {
                    tracing::warn!("403 重试上限，跳过任务");
                    return Ok(StudyResult::Forbidden);
                }
                forbidden_retry += 1;
                tracing::warn!("出现 403，尝试恢复 (第 {} 次)", forbidden_retry);

                let retry_delay = rand::thread_rng().gen_range(2.0..4.0);
                tokio::time::sleep(Duration::from_secs_f64(retry_delay)).await;

                if let Ok(Some((new_dtoken, new_duration, refreshed_meta))) =
                    fetch_video_info(client, &job.objectid, &fid, referer).await
                {
                    current_dtoken = new_dtoken;
                    duration = new_duration;
                    if let Some(refreshed_play) = refreshed_meta.get("playTime").and_then(|v| v.as_u64()) {
                        play_time = (refreshed_play / 1000).min(duration);
                        play_time_f = play_time as f64;
                        last_log_time = play_time;
                    }
                    last_iter = tokio::time::Instant::now();
                    continue;
                } else {
                    tracing::error!("会话恢复失败，刷新后的视频元数据缺少必要字段 (dtoken, duration)");
                    return Ok(StudyResult::Error);
                }
            } else if status != 200 {
                return Ok(StudyResult::Error);
            }

            let pct = if duration > 0 {
                ((play_time as f64 / duration as f64) * 100.0).round() as u64
            } else {
                100
            };
            tracing::info!(
                "视频进度上报: {} ({}/{}s, {}%)",
                job.name,
                play_time,
                duration,
                pct
            );

            wait_time = rand::thread_rng().gen_range(30..=90);
            last_log_time = play_time;
        }

        let now = tokio::time::Instant::now();
        let dt = now.duration_since(last_iter).as_secs_f64() * effective_speed;
        last_iter = now;
        play_time_f = (play_time_f + dt).min(duration as f64);
        play_time = play_time_f as u64;

        if let Some(tx) = event_tx {
            let _ = tx.send(TaskEvent::VideoProgress {
                course_id: course_id.to_string(),
                job_id: job.jobid.clone(),
                job_name: job.name.clone(),
                current_time: play_time,
                total_duration: duration,
            });
        }

        tokio::time::sleep(Duration::from_secs_f64(LOOP_INTERVAL)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_isdrag_matches_official_player() {
        assert_eq!(resolve_isdrag(0, 1794, true), ISDRAG_PLAY);
        assert_eq!(resolve_isdrag(60, 1794, false), ISDRAG_PLAYING);
        assert_eq!(resolve_isdrag(1794, 1794, false), ISDRAG_ENDED);
        assert_eq!(resolve_isdrag(1794, 1794, true), ISDRAG_ENDED);
    }

    #[test]
    fn test_resolve_effective_speed_respects_ds_0() {
        assert_eq!(
            resolve_effective_speed(2.0, "nodeId_1-cpi_2-rt_d-ds_0-ff_1"),
            1.0
        );
        assert_eq!(
            resolve_effective_speed(2.0, "nodeId_1-cpi_2-rt_d-ds_1-ff_0"),
            2.0
        );
        assert_eq!(resolve_effective_speed(1.5, "nodeId_1-cpi_2-rt_d"), 1.5);
    }
}
