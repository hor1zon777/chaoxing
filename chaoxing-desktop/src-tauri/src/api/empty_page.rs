//! 空页面任务 & 章节学习次数增加 API
//!
//! 对应 Python base.py study_emptypage() / increase_chapter_learning_count()

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rand::Rng;
use regex::Regex;

use crate::api::client::HttpClient;
use crate::error::AppError;
use crate::models::chapter::ChapterPoint;
use crate::models::video::StudyResult;

static SETLOG_RE: OnceLock<Regex> = OnceLock::new();

fn setlog_re() -> &'static Regex {
    SETLOG_RE.get_or_init(|| {
        Regex::new(r#"<script[^>]+src="(https://fystat-ans\.chaoxing\.com/log/setlog[^"]+)""#)
            .unwrap()
    })
}

fn timestamp_millis() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// 生成 21 位随机数字 jsonp 回调名（对应 Python secrets.randbelow(10**21 - 10**20) + 10**20）
fn random_jsonp_callback() -> String {
    let mut rng = rand::thread_rng();
    let first: u8 = rng.gen_range(1..=9);
    let mut s = String::with_capacity(26);
    s.push_str("jsonp");
    s.push(char::from(b'0' + first));
    for _ in 0..20 {
        let d: u8 = rng.gen_range(0..=9);
        s.push(char::from(b'0' + d));
    }
    s
}

/// 从 studentstudyAjax HTML 中提取 setlog URL
pub fn extract_setlog_url(html_text: &str) -> Option<String> {
    setlog_re()
        .captures(html_text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

/// 空页面任务学习
///
/// 对于没有任务点的章节，发送一个 studentstudyAjax 请求标记已访问
pub async fn study_emptypage(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    chapter_id: &str,
    cpi: &str,
) -> Result<StudyResult, AppError> {
    let params = [
        ("courseId", course_id),
        ("clazzid", clazz_id),
        ("chapterId", chapter_id),
        ("cpi", cpi),
        ("verificationcode", ""),
        ("mooc2", "1"),
        ("microTopicId", "0"),
        ("editorPreview", "0"),
    ];

    let resp = client
        .client
        .get("https://mooc1.chaoxing.com/mooc-ans/mycourse/studentstudyAjax")
        .query(&params)
        .timeout(Duration::from_secs(8))
        .send()
        .await?;

    if resp.status() == 200 {
        if let Ok(html) = resp.text().await {
            extract_and_send_setlog(client, &html).await;
        }
        tracing::info!("空页面任务完成: chapter_id={}", chapter_id);
        Ok(StudyResult::Success)
    } else {
        tracing::error!("空页面任务失败: {}", resp.status());
        Ok(StudyResult::Error)
    }
}

/// 访问章节页面并返回 HTML（用于提取 setlog URL）
async fn access_chapter_for_count(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    chapter_id: &str,
    chapter_title: &str,
    cpi: &str,
) -> Option<String> {
    let params = [
        ("courseId", course_id),
        ("clazzid", clazz_id),
        ("chapterId", chapter_id),
        ("cpi", cpi),
        ("verificationcode", ""),
        ("mooc2", "1"),
        ("microTopicId", "0"),
        ("editorPreview", "0"),
    ];

    let resp = match client
        .client
        .get("https://mooc1.chaoxing.com/mooc-ans/mycourse/studentstudyAjax")
        .query(&params)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("章节访问失败 -> {} ({})", chapter_title, e);
            return None;
        }
    };

    if resp.status().as_u16() != 200 {
        tracing::error!("章节访问失败 -> [{}]{}", resp.status(), chapter_title);
        return None;
    }

    match resp.text().await {
        Ok(html) => {
            tracing::info!("章节访问成功 -> {}", chapter_title);
            Some(html)
        }
        Err(e) => {
            tracing::error!("读取章节响应失败 -> {} ({})", chapter_title, e);
            None
        }
    }
}

/// 提取并请求 setlog URL（真正记录章节学习次数的接口）
async fn extract_and_send_setlog(client: &HttpClient, html_text: &str) {
    let Some(setlog_url) = extract_setlog_url(html_text) else {
        tracing::trace!("未在响应中找到 setlog URL");
        return;
    };

    match client
        .client
        .get(&setlog_url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(resp) => tracing::trace!("Setlog sent -> {}", resp.status()),
        Err(e) => tracing::trace!("Setlog failed (non-critical): {}", e),
    }
}

/// 发送章节监控心跳包到 detect.chaoxing.com
async fn send_monitor_heartbeat(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    chapter_id: &str,
    cpi: &str,
) {
    let version = timestamp_millis();
    let t = timestamp_millis();
    let callback = random_jsonp_callback();
    let fid = client.get_fid().unwrap_or_default();
    let referer_url = format!(
        "https://mooc1.chaoxing.com/mycourse/studentstudy?chapterId={}&courseId={}&clazzid={}&cpi={}&mooc2=1",
        chapter_id, course_id, clazz_id, cpi
    );

    match client
        .client
        .get("https://detect.chaoxing.com/api/monitor")
        .query(&[
            ("version", version.as_str()),
            ("refer", "http://i.mooc.chaoxing.com"),
            ("from", ""),
            ("fid", fid.as_str()),
            ("jsoncallback", callback.as_str()),
            ("t", t.as_str()),
        ])
        .header("Referer", referer_url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(resp) => tracing::trace!("Monitor heartbeat sent -> {}", resp.status()),
        Err(e) => tracing::trace!("Monitor heartbeat failed (non-critical): {}", e),
    }
}

/// 增加课程章节学习次数（轮询章节，支持暂停与取消）
///
/// 对应 Python Chaoxing.increase_chapter_learning_count()
#[allow(clippy::too_many_arguments)]
pub async fn increase_chapter_learning_count(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    cpi: &str,
    course_title: &str,
    points: &[ChapterPoint],
    target_count: u32,
    is_running: &Arc<AtomicBool>,
    is_paused: &Arc<AtomicBool>,
) -> StudyResult {
    const MAX_CONSECUTIVE_FAILURES: u32 = 10;

    tracing::info!(
        "开始为课程 [{}] 增加章节学习次数, 目标总次数: {}, 章节数: {}",
        course_title,
        target_count,
        points.len()
    );

    if points.is_empty() || target_count == 0 {
        tracing::warn!("课程 [{}] 章节列表为空或目标次数为 0, 跳过章节学习次数增加", course_title);
        return StudyResult::Success;
    }

    let mut total = 0u32;
    let mut consecutive_failures = 0u32;

    while total < target_count {
        for point in points {
            if total >= target_count {
                break;
            }
            if !is_running.load(Ordering::SeqCst) {
                tracing::info!("章节学习次数增加任务已取消: {}", course_title);
                return StudyResult::Cancelled;
            }
            while is_paused.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !is_running.load(Ordering::SeqCst) {
                    return StudyResult::Cancelled;
                }
            }

            client.rate_limiter.limit_rate().await;
            let jitter = rand::thread_rng().gen_range(0.0..0.2);
            tokio::time::sleep(Duration::from_secs_f64(jitter)).await;

            let Some(html_text) = access_chapter_for_count(
                client,
                course_id,
                clazz_id,
                &point.id,
                &point.title,
                cpi,
            )
            .await
            else {
                tracing::error!("章节学习次数增加失败, 当前章节: {}", point.title);
                consecutive_failures += 1;
                if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                    tracing::error!(
                        "章节学习次数增加连续失败 {} 次, 终止任务",
                        consecutive_failures
                    );
                    return StudyResult::Error;
                }
                continue;
            };

            consecutive_failures = 0;

            // 第 1 步：提取并执行 setlog URL（真正计次 API）
            extract_and_send_setlog(client, &html_text).await;

            // 第 2 步：首次 monitor 心跳包
            send_monitor_heartbeat(client, course_id, clazz_id, &point.id, cpi).await;

            // 第 3 步：停留 30 秒（每 500ms 检查取消与暂停）
            let mut waited_ms = 0u64;
            while waited_ms < 30_000 {
                if !is_running.load(Ordering::SeqCst) {
                    return StudyResult::Cancelled;
                }
                if is_paused.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                waited_ms += 500;
            }

            // 第 4 步：30 秒后的第二次 monitor 心跳包
            send_monitor_heartbeat(client, course_id, clazz_id, &point.id, cpi).await;

            total += 1;
            tracing::info!(
                "课程 [{}] 章节学习次数进度: {}/{}",
                course_title,
                total,
                target_count
            );
        }
    }

    tracing::info!(
        "课程 [{}] 章节学习次数增加完成, 共完成: {} 次",
        course_title,
        total
    );
    StudyResult::Success
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_setlog_url() {
        let html = r#"<html><script type="text/javascript" src="https://fystat-ans.chaoxing.com/log/setlog?personid=1&courseId=2&encode=abc"></script></html>"#;
        assert_eq!(
            extract_setlog_url(html).as_deref(),
            Some("https://fystat-ans.chaoxing.com/log/setlog?personid=1&courseId=2&encode=abc")
        );
        assert!(extract_setlog_url("<html>no setlog</html>").is_none());
    }

    #[test]
    fn test_random_jsonp_callback_format() {
        let cb = random_jsonp_callback();
        assert!(cb.starts_with("jsonp"));
        assert_eq!(cb.len(), 5 + 21);
        assert!(cb[5..].chars().all(|c| c.is_ascii_digit()));
        assert_ne!(cb.as_bytes()[5], b'0');
    }
}
