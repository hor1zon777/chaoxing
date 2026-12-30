//! 章节检测（答题）API
//!
//! 对应 Python Chaoxing.study_work()
//! 完整流程: 获取题目 -> 解析 -> 搜题 -> 匹配选项 -> 提交/保存

use std::collections::HashMap;

use regex::Regex;
use std::sync::OnceLock;
use tracing;

use crate::api::client::HttpClient;
use crate::error::AppError;
use crate::font::decoder::FontDecoder;
use crate::models::events::TaskEvent;
use crate::models::job::{Job, JobInfo};
use crate::models::video::StudyResult;
use crate::models::work::QuestionType;
use crate::parser::questions::{parse_questions_info, QuestionsFormData};
use crate::tiku::answer_check::cut;
use crate::tiku::TikuManager;

/// 选项字母前缀清理正则
static CLEAN_RE: OnceLock<Regex> = OnceLock::new();
static OPTION_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
static NORM_PUNCT_RE: OnceLock<Regex> = OnceLock::new();
static WHITESPACE_RE: OnceLock<Regex> = OnceLock::new();
static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();
static RECORD_TIMES_RE: OnceLock<Regex> = OnceLock::new();
static RECORD_SCORE_RE: OnceLock<Regex> = OnceLock::new();
static DETAIL_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
static DETAIL_TITLE_RE: OnceLock<Regex> = OnceLock::new();
static DETAIL_SCORE_RE: OnceLock<Regex> = OnceLock::new();
static ANS_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
static ALNUM_UPPER_RE: OnceLock<Regex> = OnceLock::new();

fn clean_re() -> &'static Regex {
    CLEAN_RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z]\s*[.、:：)?）]?\s*|[.,!?;:，。！？；：]").unwrap()
    })
}

fn option_prefix_re() -> &'static Regex {
    OPTION_PREFIX_RE.get_or_init(|| Regex::new(r"^[A-Za-z]\s*[.、:：)?）]?\s*").unwrap())
}

fn norm_punct_re() -> &'static Regex {
    NORM_PUNCT_RE.get_or_init(|| {
        Regex::new(r#"[，。、！？；：,.!?;:()（）\[\]【】"“”‘’\-_/\\|]"#).unwrap()
    })
}

fn whitespace_re() -> &'static Regex {
    WHITESPACE_RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn html_tag_re() -> &'static Regex {
    HTML_TAG_RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap())
}

fn record_times_re() -> &'static Regex {
    RECORD_TIMES_RE.get_or_init(|| Regex::new(r#"viewNum">第(\d+)次"#).unwrap())
}

fn record_score_re() -> &'static Regex {
    RECORD_SCORE_RE.get_or_init(|| Regex::new(r#"viewScore">([\d.]+)分"#).unwrap())
}

fn detail_block_re() -> &'static Regex {
    DETAIL_BLOCK_RE.get_or_init(|| {
        Regex::new(r#"<div class="TiMu[^"]*singleQuesId" data="(\d+)"[^>]*>"#).unwrap()
    })
}

fn detail_title_re() -> &'static Regex {
    DETAIL_TITLE_RE.get_or_init(|| Regex::new(r#"(?s)newZy_TItle">(.*?)</span>(.*?)</div>"#).unwrap())
}

fn detail_score_re() -> &'static Regex {
    DETAIL_SCORE_RE.get_or_init(|| Regex::new(r"本次成绩<i>([\d.]+)</i>分").unwrap())
}

fn ans_prefix_re() -> &'static Regex {
    ANS_PREFIX_RE.get_or_init(|| Regex::new(r"^[A-Z][.、:：)?）]").unwrap())
}

fn alnum_upper_re() -> &'static Regex {
    ALNUM_UPPER_RE.get_or_init(|| Regex::new(r"^[A-Z0-9]+$").unwrap())
}

/// 章节检测自动重做配置
#[derive(Debug, Clone, Copy)]
pub struct WorkRetryConfig {
    /// 是否允许答错后自动重做（默认 false：仅单轮提交并核验成绩）
    pub redo_enabled: bool,
    /// 允许的最大重做次数（不含首轮，默认 3）
    pub max_retries: u32,
}

impl Default for WorkRetryConfig {
    fn default() -> Self {
        Self {
            redo_enabled: false,
            max_retries: 3,
        }
    }
}

/// 作答详情单题解析结果
#[derive(Debug, Clone, PartialEq)]
struct WorkRecordQuestion {
    id: String,
    title: String,
    type_label: String,
    my_answer: String,
    correct_answer: String,
    parse_ok: bool,
}

/// 成绩核验结果
#[derive(Debug, Clone)]
struct WorkCheckResult {
    all_correct: bool,
    feedback: Vec<String>,
    score: f64,
    times: u32,
    unknown: usize,
}

/// 学习作业/章节检测
///
/// 对应 Python Chaoxing.study_work()
/// 完整答题流程：获取题目HTML -> 解析题目 -> 搜题 -> 匹配选项 -> 提交 -> 核验成绩 -> 按需带错题反馈重做
#[allow(clippy::too_many_arguments)]
pub async fn study_work(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    cpi: &str,
    job: &Job,
    job_info: &JobInfo,
    tiku: &TikuManager,
    retry_cfg: WorkRetryConfig,
    event_tx: Option<&tokio::sync::mpsc::UnboundedSender<TaskEvent>>,
) -> Result<StudyResult, AppError> {
    if tiku.disabled {
        tracing::info!("题库未启用，跳过章节检测: {}", job.name);
        return Ok(StudyResult::Success);
    }

    if tiku.should_skip_subsequent_works() {
        tracing::warn!(
            "由于此前 AI 大模型重试后仍未返回答案，跳过后续作业: {}",
            job.name
        );
        return Ok(StudyResult::Skipped);
    }

    // 获取题目页面 HTML —— 仅剥离一次前缀，避免 jobid 含内嵌 "work-" 子串被误删
    let work_id = job
        .jobid
        .strip_prefix("work-")
        .unwrap_or(&job.jobid)
        .to_string();

    // 题库为 AI 大模型时，提交后不做答案对比也不执行重做尝试
    let skip_check_and_redo = tiku.is_ai_provider();

    // work_redo_enabled=false 或使用 AI 大模型题库时为单轮模式，不自动重做
    let max_retries = if !skip_check_and_redo && retry_cfg.redo_enabled {
        retry_cfg.max_retries.max(1)
    } else {
        0
    };
    let mut feedback_history: Option<Vec<String>> = None;
    let mut last_submitted_score: Option<f64> = None;

    for attempt in 0..=max_retries {
        if attempt > 0 {
            tracing::info!(
                "第 {}/{} 轮重新作答章节检测（已携带上一轮错题反馈）: {}",
                attempt + 1,
                max_retries + 1,
                job.name
            );
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }

        let questions_data = match fetch_questions(
            client, course_id, clazz_id, &work_id, &job.jobid, job_info, &job.enc,
        )
        .await
        {
            Ok(data) => data,
            Err(AppError::Other(msg)) if msg.contains("教师未创建完成该测验") => {
                tracing::warn!("跳过章节检测: {}", msg);
                return Ok(StudyResult::Success);
            }
            Err(e) => {
                if attempt > 0 {
                    tracing::error!(
                        "重做轮无法获取题目(上一轮提交成绩 {:?} 分), 该课程可能仅允许作答一次: {}",
                        last_submitted_score,
                        e
                    );
                } else {
                    tracing::error!("获取章节检测题目失败, 达到最大重试次数: {}", e);
                }
                return Ok(StudyResult::Error);
            }
        };

        let total_questions = questions_data.questions.len();
        if total_questions == 0 {
            tracing::warn!("章节检测: 未获取到题目");
            return Ok(StudyResult::Success);
        }

        if skip_check_and_redo {
            tracing::info!(
                "章节检测开始: {} (共 {} 道题目，题库: {})",
                job.name,
                total_questions,
                tiku.provider.name()
            );
        } else {
            tracing::info!(
                "章节检测开始: {} (共 {} 道题目，题库: {}，第 {}/{} 轮)",
                job.name,
                total_questions,
                tiku.provider.name(),
                attempt + 1,
                max_retries + 1
            );
        }

        // 批量搜题并匹配答案（AI 题库将整份作业所有题目一起提问；重做轮携带错题反馈并跳过缓存）
        let mut found_answers = 0u32;
        let mut answer_map: HashMap<String, String> = HashMap::new();
        let mut answer_source_map: HashMap<String, String> = HashMap::new();

        let batch_questions: Vec<crate::tiku::BatchQuestion<'_>> = questions_data
            .questions
            .iter()
            .map(|q| crate::tiku::BatchQuestion {
                title: q.title.as_str(),
                q_type: question_type_to_str(&q.question_type),
                options: q.options.as_str(),
            })
            .collect();

        if !tiku.wait_if_paused().await {
            return Ok(StudyResult::Cancelled);
        }

        let query_results = tiku
            .query_all_with_feedback(&batch_questions, feedback_history.as_deref())
            .await;

        if !tiku.wait_if_paused().await {
            return Ok(StudyResult::Cancelled);
        }

        for (q, query_result) in questions_data.questions.iter().zip(query_results.iter()) {
            let q_type_str = question_type_to_str(&q.question_type);

            let (answer, source) = if let Some(ref res) = query_result.answer {
                // 根据题目类型匹配答案到选项
                let matched = match q_type_str {
                    "multiple" => match_multiple_answer(res, &q.options),
                    "single" => match_single_answer(res, &q.options),
                    "judgement" => {
                        if tiku.judgement_select(res) {
                            "true".to_string()
                        } else {
                            "false".to_string()
                        }
                    }
                    "completion" | "shortanswer" => res.trim().to_string(),
                    _ => res.clone(),
                };

                if matched.is_empty() {
                    if q_type_str == "completion" || q_type_str == "shortanswer" {
                        tracing::warn!(
                            "AI 返回填空/简答答案 '{}' 但内容为空，跳过该题（不保存不提交）: {}",
                            res,
                            q.title
                        );
                        (String::new(), "skip")
                    } else {
                        tracing::warn!("AI 答案 '{}' 未能匹配选项，使用随机答案", res);
                        (random_answer(q_type_str, &q.options), "random")
                    }
                } else {
                    tracing::info!("AI 匹配成功: {} -> {}", q.title, matched);
                    found_answers += 1;
                    (matched, "cover")
                }
            } else if q_type_str == "completion" || q_type_str == "shortanswer" {
                // 填空/简答题 AI 失败：跳过该题，不写入提交表单
                if tiku.is_ai_provider() {
                    tiku.mark_skip_subsequent_works();
                    tracing::warn!(
                        "AI 未返回填空/简答答案（已重试 {} 次仍失败）: {}，跳过该题（不保存不提交），本作业结束后将跳过后续作业",
                        tiku.ai_retry_times(),
                        q.title
                    );
                } else {
                    tracing::warn!(
                        "题库未返回填空/简答答案: {}，跳过该题（不保存不提交）",
                        q.title
                    );
                }
                (String::new(), "skip")
            } else {
                if tiku.is_ai_provider() {
                    tiku.mark_skip_subsequent_works();
                    tracing::warn!(
                        "AI 未返回答案（已重试 {} 次仍失败）: {}，使用随机答案，本作业结束后将跳过后续作业",
                        tiku.ai_retry_times(),
                        q.title
                    );
                } else {
                    tracing::warn!("题库未返回答案: {}，使用随机答案", q.title);
                }
                (random_answer(q_type_str, &q.options), "random")
            };

            answer_source_map.insert(q.id.clone(), source.to_string());
            answer_map.insert(q.id.clone(), answer.clone());

            // 发送答题事件
            if let Some(tx) = event_tx {
                let _ = tx.send(TaskEvent::WorkQuestionAnswered {
                    course_id: course_id.to_string(),
                    question_title: q.title.clone(),
                    answer: answer.clone(),
                    source: source.to_string(),
                });
            }
        }

        let cover_rate = if total_questions > 0 {
            (found_answers as f64 / total_questions as f64) * 100.0
        } else {
            100.0
        };
        tracing::info!(
            "章节检测完成: 命中率 {:.0}% ({}/{})",
            cover_rate,
            found_answers,
            total_questions
        );

        // 决定提交模式
        let py_flag = determine_py_flag(tiku, cover_rate);

        // 组建提交表单
        let form_data = build_submit_form(
            &questions_data,
            &answer_map,
            &answer_source_map,
            &py_flag,
        );

        // 提交答案
        let submit_result = submit_work(client, &form_data, &py_flag).await?;

        // 发送作业提交事件
        if let Some(tx) = event_tx {
            let _ = tx.send(TaskEvent::WorkSubmitted {
                course_id: course_id.to_string(),
                chapter_title: job.name.clone(),
                cover_rate,
                submitted: py_flag.is_empty(),
            });
        }

        if submit_result.is_failure() {
            return Ok(submit_result);
        }

        // 若只是保存未提交，或当前为 AI 大模型题库，直接结束，不做答案对比与重做尝试
        if py_flag == "1" || skip_check_and_redo {
            return Ok(StudyResult::Success);
        }

        // 提交后检查成绩与错题详情
        let Some(result_info) =
            check_work_result(client, course_id, clazz_id, cpi, job, job_info, &form_data).await
        else {
            // 无法获取成绩详情（如接口异常），按原行为返回成功，避免误判失败
            return Ok(StudyResult::Success);
        };

        let score = result_info.score;
        let unknown = result_info.unknown;
        if result_info.all_correct {
            tracing::info!("章节检测全部正确（成绩 {} 分），通过！", score);
            return Ok(StudyResult::Success);
        }
        if score >= 99.95 {
            if unknown > 0 {
                tracing::warn!(
                    "成绩 {} 分达到满分, 以分数为准通过（{} 题答案字段未能解析, 建议人工复核）",
                    score,
                    unknown
                );
            } else {
                tracing::info!(
                    "逐题比对存在格式差异, 但成绩 {} 分达到满分, 以分数为准, 通过！",
                    score
                );
            }
            return Ok(StudyResult::Success);
        }
        if unknown > 0 {
            tracing::warn!(
                "{} 题答案字段解析失败且成绩 {} 分未达满分, 跳过重做判定",
                unknown,
                score
            );
            return Ok(StudyResult::Success);
        }

        let wrong_count = result_info.feedback.len();
        if attempt >= max_retries {
            tracing::warn!(
                "章节检测有 {}/{} 题回答错误（成绩 {} 分），已保留本次成绩, 请人工检查处理",
                wrong_count,
                total_questions,
                score
            );
            return Ok(StudyResult::Success);
        }

        tracing::warn!(
            "章节检测有 {}/{} 题回答错误（成绩 {} 分），已将错误反馈给AI，准备重新作答提交 (第 {}/{} 轮)",
            wrong_count,
            total_questions,
            score,
            attempt + 1,
            max_retries + 1
        );
        feedback_history = Some(result_info.feedback);
        last_submitted_score = Some(score);
    }

    tracing::error!(
        "章节检测重试 {} 次仍未全部正确，请人工检查处理",
        max_retries + 1
    );
    Ok(StudyResult::Error)
}

/// 获取题目页面并解析
///
/// 对应 Python fetch_response()（带重试）
/// 与 Python 原版保持一致：使用主 client，让 reqwest 自动跟随重定向
async fn fetch_questions(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    work_id: &str,
    jobid: &str,
    job_info: &JobInfo,
    enc: &str,
) -> Result<QuestionsFormData, AppError> {
    let api_url = "https://mooc1.chaoxing.com/mooc-ans/api/work";

    let params: Vec<(&str, &str)> = vec![
        ("api", "1"),
        ("workId", work_id),
        ("jobid", jobid),
        ("originJobId", jobid),
        ("needRedirect", "true"),
        ("skipHeader", "true"),
        ("knowledgeid", &job_info.knowledgeid),
        ("ktoken", &job_info.ktoken),
        ("cpi", &job_info.cpi),
        ("ut", "s"),
        ("clazzId", clazz_id),
        ("type", ""),
        ("enc", enc),
        ("mooc2", "1"),
        ("courseid", course_id),
    ];

    let mut last_err = None;

    for attempt in 0..3u32 {
        client.rate_limiter.limit_rate().await;

        let resp = client.client.get(api_url).query(&params).send().await;

        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("请求失败: {}，重试中... ({}/3)", e, attempt + 1);
                last_err = Some(AppError::Network(e));
                let delay = std::time::Duration::from_secs(2u64.pow(attempt + 1));
                tokio::time::sleep(delay).await;
                continue;
            }
        };

        let status = resp.status().as_u16();

        let html = if status == 200 {
            match resp.text().await {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("响应解码失败: {}，重试中... ({}/3)", e, attempt + 1);
                    last_err = Some(AppError::Parse(e.to_string()));
                    let delay = std::time::Duration::from_secs(2u64.pow(attempt + 1));
                    tokio::time::sleep(delay).await;
                    continue;
                }
            }
        } else {
            let body_preview = resp.text().await.unwrap_or_default();
            let preview: String = body_preview.chars().take(500).collect();
            tracing::warn!(
                "服务器返回错误状态码: {}，响应预览: {}，重试中... ({}/3)",
                status,
                preview.replace('\n', " "),
                attempt + 1
            );
            last_err = Some(AppError::Other(format!(
                "服务器返回错误状态码: {}",
                status
            )));
            let delay = std::time::Duration::from_secs(2u64.pow(attempt + 1));
            tokio::time::sleep(delay).await;
            continue;
        };

        // 检查是否教师未创建完成
        if html.contains("教师未创建完成该测验") {
            return Err(AppError::Other("教师未创建完成该测验".to_string()));
        }

        // 尝试构造字体解码器：当题目页含有 <style id="cxSecretStyle"> 时使用
        let font_decoder = FontDecoder::from_html(&html);
        if font_decoder.is_some() {
            tracing::info!("检测到加密字体，启用字体解密");
        }

        // 解析题目（解析失败也重试，与 Python 行为一致）
        let questions = match parse_questions_info(
            &html,
            font_decoder.as_ref().map(|d| d as &dyn crate::parser::questions::FontDecoder),
        ) {
            Ok(q) => q,
            Err(e) => {
                tracing::warn!("题目解析失败: {}，重试中... ({}/3)", e, attempt + 1);
                last_err = Some(e);
                let delay = std::time::Duration::from_secs(2u64.pow(attempt + 1));
                tokio::time::sleep(delay).await;
                continue;
            }
        };

        if !questions.questions.is_empty() {
            return Ok(questions);
        }

        let preview: String = html.chars().take(200).collect();
        tracing::warn!(
            "未解析到题目 (HTML 预览: {})，重试中... ({}/3)",
            preview.replace('\n', " "),
            attempt + 1
        );
        last_err = Some(AppError::Other(format!(
            "响应中未能解析到题目 (body 前200字: {})",
            preview.replace('\n', " ")
        )));
        let delay = std::time::Duration::from_secs(2u64.pow(attempt + 1));
        tokio::time::sleep(delay).await;
    }

    Err(last_err.unwrap_or_else(|| AppError::Other("获取题目超过最大重试次数".to_string())))
}

/// 匹配单选题答案到选项
fn match_single_answer(answer: &str, options: &str) -> String {
    let trimmed = answer.trim();

    // 如果答案本身就是一个选项字母 (A-Z)，直接返回
    if trimmed.len() == 1 {
        let c = trimmed.chars().next().unwrap();
        if c.is_ascii_uppercase() {
            // 验证该字母是否在选项中存在
            let first_chars: Vec<char> = options
                .split('\n')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.chars().next())
                .collect();
            if first_chars.contains(&c) {
                return c.to_string();
            }
        }
    }

    let options_list = match cut(options) {
        Some(list) => list,
        None => return String::new(),
    };
    let cleaned = clean_res(&[answer.to_string()]);
    if cleaned.is_empty() {
        return String::new();
    }

    for o in &options_list {
        if is_subsequence(&cleaned[0], o) {
            return o.chars().next().map(|c| c.to_string()).unwrap_or_default();
        }
    }

    best_option_by_similarity(&cleaned[0], &options_list, 0.8)
}

/// 匹配多选题答案到选项
fn match_multiple_answer(answer: &str, options: &str) -> String {
    let options_list = match cut(options) {
        Some(list) => list,
        None => return String::new(),
    };

    let answer_parts = match cut(answer) {
        Some(list) => list,
        None => return String::new(),
    };

    let cleaned_answers = clean_res(&answer_parts);

    // 检查是否所有清理后的答案都是单个字母（AI 直接返回了 ABCD）
    let all_single_letters = cleaned_answers
        .iter()
        .all(|a| a.len() == 1 && a.chars().next().map_or(false, |c| c.is_ascii_uppercase()));

    if all_single_letters {
        let first_chars: Vec<char> = options_list
            .iter()
            .filter_map(|o| o.chars().next())
            .collect();
        let mut result = String::new();
        for a in &cleaned_answers {
            let c = a.chars().next().unwrap();
            if first_chars.contains(&c) {
                result.push(c);
            }
        }
        if !result.is_empty() {
            let mut chars: Vec<char> = result.chars().collect();
            chars.sort();
            return chars.into_iter().collect();
        }
    }

    // 子序列匹配 + 相似度兜底匹配
    let mut result = String::new();
    for a in &cleaned_answers {
        let mut matched = false;
        for o in &options_list {
            if is_subsequence(a, o) {
                if let Some(first_char) = o.chars().next() {
                    result.push(first_char);
                }
                matched = true;
                break;
            }
        }
        if !matched {
            let best = best_option_by_similarity(a, &options_list, 0.8);
            if !best.is_empty() {
                result.push_str(&best);
            }
        }
    }

    // 排序并去重，否则提交失败
    let mut chars: Vec<char> = result.chars().collect();
    chars.sort();
    chars.dedup();
    chars.into_iter().collect()
}

/// 清理答案中的字母编号和标点符号
///
/// 对应 Python clean_res()
fn clean_res(items: &[String]) -> Vec<String> {
    let re = clean_re();
    items
        .iter()
        .map(|c| {
            if c.chars().count() > 1 {
                re.replace_all(c, "").trim().to_string()
            } else {
                c.clone()
            }
        })
        .collect()
}

/// 判断 a 是否是 o 的子序列（不区分大小写）
///
/// 对应 Python is_subsequence()
fn is_subsequence(a: &str, o: &str) -> bool {
    let a_lower = a.to_lowercase();
    let o_lower = o.to_lowercase();
    let mut o_chars = o_lower.chars();
    a_lower.chars().all(|c| o_chars.any(|oc| oc == c))
}

/// 归一化选项/答案文本（统一异体字、去除字母编号/空白/标点、转小写）
fn normalize_text(text: &str) -> String {
    let mapped: String = text
        .chars()
        .map(|c| match c {
            '⻛' => '风',
            '⻔' => '门',
            '⻋' => '车',
            '⻢' => '马',
            other => other,
        })
        .collect();
    let no_prefix = option_prefix_re().replace(&mapped, "");
    let no_ws = whitespace_re().replace_all(&no_prefix, "");
    let no_punct = norm_punct_re().replace_all(&no_ws, "");
    no_punct.to_lowercase()
}

/// 计算两个字符序列的相似度（2 * LCS / (len_a + len_b)）
fn similarity_ratio(a: &str, b: &str) -> f64 {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let total = ac.len() + bc.len();
    if total == 0 {
        return 1.0;
    }
    let mut prev = vec![0usize; bc.len() + 1];
    let mut curr = vec![0usize; bc.len() + 1];
    for ca in &ac {
        for (j, cb) in bc.iter().enumerate() {
            curr[j + 1] = if ca == cb {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
        curr.fill(0);
    }
    (2.0 * prev[bc.len()] as f64) / (total as f64)
}

/// 相似度兜底匹配选项
fn best_option_by_similarity(target: &str, options: &[String], threshold: f64) -> String {
    let target_norm = normalize_text(target);
    if target_norm.is_empty() || options.is_empty() {
        return String::new();
    }

    let mut best_letter = String::new();
    let mut best_score = 0.0f64;
    for option in options {
        let option_text = option_prefix_re().replace(option, "");
        let option_norm = normalize_text(option_text.trim());
        if option_norm.is_empty() {
            continue;
        }
        let score = similarity_ratio(&target_norm, &option_norm);
        if score > best_score {
            best_score = score;
            best_letter = option.chars().next().map(|c| c.to_string()).unwrap_or_default();
        }
    }

    if best_score >= threshold {
        tracing::info!(
            "相似度兜底匹配成功: {} (score={:.2}, threshold={:.2})",
            best_letter,
            best_score,
            threshold
        );
        best_letter
    } else {
        String::new()
    }
}

/// 解析章节检测作答记录列表页面（/work/record-list）
fn parse_work_record_list(html_text: &str) -> Vec<(u32, f64)> {
    let times_list: Vec<&str> = record_times_re()
        .captures_iter(html_text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    let scores_raw: Vec<&str> = record_score_re()
        .captures_iter(html_text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();

    let scores: Vec<&str> = if times_list.len() != scores_raw.len() {
        tracing::warn!(
            "作答记录次数/成绩数量不匹配({}/{}), 成绩按0处理",
            times_list.len(),
            scores_raw.len()
        );
        vec!["0"; times_list.len()]
    } else {
        scores_raw
    };

    let mut records = Vec::new();
    for (t_str, s_str) in times_list.into_iter().zip(scores.into_iter()) {
        if let (Ok(t), Ok(s)) = (t_str.parse::<u32>(), s_str.parse::<f64>()) {
            records.push((t, s));
        }
    }
    records
}

/// 从单题 HTML 块提取 "我的答案" / "正确答案"（多模式兼容不同页面变体）
fn extract_record_answer(block: &str, label: &str) -> Option<String> {
    let patterns = [
        format!(r#"(?s){}[:：]</span>\s*<div class="fl answerCon">\s*(.*?)\s*</div>"#, label),
        format!(
            r#"(?s){}[:：]\s*</span>\s*<div[^>]*class="[^"]*answerCon[^"]*"[^>]*>\s*(.*?)\s*</div>"#,
            label
        ),
        format!(r#"(?s){}[:：]\s*</span>\s*<span[^>]*>\s*(.*?)\s*</span>"#, label),
    ];

    for pat in &patterns {
        if let Ok(re) = Regex::new(pat) {
            if let Some(caps) = re.captures(block) {
                if let Some(m) = caps.get(1) {
                    let stripped = html_tag_re().replace_all(m.as_str(), "");
                    return Some(stripped.trim().to_string());
                }
            }
        }
    }
    None
}

/// 解析章节检测单次作答详情页面（/work/record-detail 或已提交详情页）
fn parse_work_record_detail(html_text: &str) -> Vec<WorkRecordQuestion> {
    let mut starts: Vec<(usize, usize, String)> = Vec::new();
    for caps in detail_block_re().captures_iter(html_text) {
        if let (Some(full), Some(qid)) = (caps.get(0), caps.get(1)) {
            starts.push((full.start(), full.end(), qid.as_str().to_string()));
        }
    }

    let mut questions = Vec::new();
    for i in 0..starts.len() {
        let (_, body_start, ref qid) = starts[i];
        let block_end = if i + 1 < starts.len() {
            starts[i + 1].0
        } else {
            html_text.len()
        };
        let qb = &html_text[body_start..block_end];

        let (type_label, title) = if let Some(tm) = detail_title_re().captures(qb) {
            let t_label = html_tag_re()
                .replace_all(tm.get(1).map(|m| m.as_str()).unwrap_or(""), "")
                .trim()
                .to_string();
            let raw_title = html_tag_re().replace_all(tm.get(2).map(|m| m.as_str()).unwrap_or(""), "");
            let clean_title = whitespace_re().replace_all(&raw_title, " ").trim().to_string();
            (t_label, clean_title)
        } else {
            (String::new(), String::new())
        };

        let my_raw = extract_record_answer(qb, "我的答案");
        let correct_raw = extract_record_answer(qb, "正确答案");
        let parse_ok = my_raw.is_some() && correct_raw.is_some();

        questions.push(WorkRecordQuestion {
            id: qid.clone(),
            title,
            type_label,
            my_answer: my_raw.unwrap_or_default(),
            correct_answer: correct_raw.unwrap_or_default(),
            parse_ok,
        });
    }

    questions
}

/// 作答详情答案归一化（对应 Python normalize_answer_text）
fn normalize_answer_text(ans: &str) -> String {
    const JUDGE_TRUE: &[&str] = &["TRUE", "T", "1", "对", "正确", "√", "是", "YES", "Y"];
    const JUDGE_FALSE: &[&str] = &[
        "FALSE", "F", "0", "错", "错误", "×", "X", "否", "NO", "N", "不对", "不正确",
    ];

    let s = whitespace_re().replace_all(ans, "").to_uppercase();
    if JUDGE_TRUE.contains(&s.as_str()) {
        return "TRUE".to_string();
    }
    if JUDGE_FALSE.contains(&s.as_str()) {
        return "FALSE".to_string();
    }
    if alnum_upper_re().is_match(&s) {
        return s;
    }
    let no_prefix = ans_prefix_re().replace(&s, "");
    norm_punct_re().replace_all(&no_prefix, "").into_owned()
}

/// 逐题比对作答详情，返回 (all_correct, feedback, unknown)
fn evaluate_work_detail(detail: &[WorkRecordQuestion]) -> (bool, Vec<String>, usize) {
    let mut feedback = Vec::new();
    let mut all_correct = true;
    let mut unknown = 0usize;

    for q in detail {
        if !q.parse_ok {
            unknown += 1;
            all_correct = false;
            continue;
        }
        let my_ans = q.my_answer.trim();
        let correct_ans = q.correct_answer.trim();
        if normalize_answer_text(my_ans) != normalize_answer_text(correct_ans) {
            all_correct = false;
            feedback.push(format!(
                "- 题目：{}\n  题型：{}\n  你的上次答案：{}\n  正确答案：{}",
                q.title,
                q.type_label,
                if my_ans.is_empty() { "(空)" } else { my_ans },
                if correct_ans.is_empty() { "(空)" } else { correct_ans },
            ));
        }
    }

    (all_correct, feedback, unknown)
}

/// 章节检测提交后，查询最新一次作答成绩与对错详情
async fn check_work_result(
    client: &HttpClient,
    course_id: &str,
    clazz_id: &str,
    cpi: &str,
    job: &Job,
    job_info: &JobInfo,
    form_data: &HashMap<String, String>,
) -> Option<WorkCheckResult> {
    let work_id = form_data
        .get("workId")
        .filter(|s| !s.is_empty())
        .or_else(|| form_data.get("workRelationId").filter(|s| !s.is_empty()))
        .cloned()
        .unwrap_or_else(|| job.jobid.strip_prefix("work-").unwrap_or(&job.jobid).to_string());
    let work_answer_id = form_data.get("workAnswerId").cloned().unwrap_or_default();
    let effective_cpi = if !cpi.is_empty() {
        cpi.to_string()
    } else if !job_info.cpi.is_empty() {
        job_info.cpi.clone()
    } else {
        form_data.get("cpi").cloned().unwrap_or_default()
    };

    // 1. 获取作答记录列表（提交后服务端异步生成记录，需等待并多次重试）
    let mut records: Vec<(u32, f64)> = Vec::new();
    for attempt in 0..5u32 {
        let resp = client
            .client
            .get("https://mooc1.chaoxing.com/mooc-ans/work/record-list")
            .query(&[
                ("courseId", course_id),
                ("classId", clazz_id),
                ("workId", work_id.as_str()),
                ("workAnswerId", work_answer_id.as_str()),
                ("cpi", effective_cpi.as_str()),
                ("api", "1"),
                ("mooc2", "1"),
                ("ut", "s"),
            ])
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await;

        match resp {
            Ok(r) => {
                if let Ok(text) = r.text().await {
                    records = parse_work_record_list(&text);
                    if !records.is_empty() {
                        break;
                    }
                }
            }
            Err(e) => {
                tracing::warn!("获取章节检测作答记录失败 (第{}次): {}", attempt + 1, e);
            }
        }
        if attempt < 4 {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        }
    }

    if records.is_empty() {
        // 兜底：重新访问题目页判断
        tracing::warn!("无法获取章节检测作答记录，尝试通过题目页状态判断");
        let fallback_work_id = job.jobid.strip_prefix("work-").unwrap_or(&job.jobid);
        let resp = match client
            .client
            .get("https://mooc1.chaoxing.com/mooc-ans/api/work")
            .query(&[
                ("api", "1"),
                ("workId", fallback_work_id),
                ("jobid", job.jobid.as_str()),
                ("originJobId", job.jobid.as_str()),
                ("needRedirect", "true"),
                ("skipHeader", "true"),
                ("knowledgeid", job_info.knowledgeid.as_str()),
                ("ktoken", job_info.ktoken.as_str()),
                ("cpi", effective_cpi.as_str()),
                ("ut", "s"),
                ("clazzId", clazz_id),
                ("type", ""),
                ("enc", job.enc.as_str()),
                ("mooc2", "1"),
                ("courseid", course_id),
            ])
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("兜底判断章节检测状态失败: {}", e);
                return None;
            }
        };

        let html = match resp.text().await {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("兜底读取章节检测页面失败: {}", e);
                return None;
            }
        };

        if html.contains("answerwqbid") {
            tracing::warn!("题目页仍可编辑, 推断章节检测未全部正确(未核对成绩)");
            return Some(WorkCheckResult {
                all_correct: false,
                feedback: Vec::new(),
                score: 0.0,
                times: 0,
                unknown: 0,
            });
        } else if html.contains("正确答案") && html.contains("我的答案") {
            let detail = parse_work_record_detail(&html);
            if !detail.is_empty() {
                let (all_correct, feedback, unknown) = evaluate_work_detail(&detail);
                let score = detail_score_re()
                    .captures(&html)
                    .and_then(|c| c.get(1))
                    .and_then(|m| m.as_str().parse::<f64>().ok())
                    .unwrap_or(0.0);
                return Some(WorkCheckResult {
                    all_correct,
                    feedback,
                    score,
                    times: 0,
                    unknown,
                });
            }
        }
        return None;
    }

    let (latest_times, latest_score) = records
        .iter()
        .copied()
        .max_by_key(|(t, _)| *t)
        .unwrap_or((0, 0.0));
    let times_str = latest_times.to_string();

    // 2. 获取最新一次作答详情
    let resp = match client
        .client
        .get("https://mooc1.chaoxing.com/mooc-ans/work/record-detail")
        .query(&[
            ("courseId", course_id),
            ("classId", clazz_id),
            ("workId", work_id.as_str()),
            ("workAnswerId", work_answer_id.as_str()),
            ("times", times_str.as_str()),
            ("cpi", effective_cpi.as_str()),
            ("ut", "s"),
            ("isdisplaytable", "0"),
            ("firstHeader", "2"),
            ("isWork", "false"),
            ("workSystem", "0"),
            ("api", "1"),
            ("archive", "false"),
            ("mooc2", "1"),
        ])
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("获取章节检测作答详情失败: {}", e);
            return None;
        }
    };

    let detail_html = match resp.text().await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("读取章节检测作答详情失败: {}", e);
            return None;
        }
    };

    let detail = parse_work_record_detail(&detail_html);
    if detail.is_empty() {
        tracing::warn!("章节检测作答详情解析为空，跳过成绩检查");
        return None;
    }

    let (all_correct, feedback, unknown) = evaluate_work_detail(&detail);
    tracing::debug!(
        "章节检测成绩: {} 分, 全部正确: {}, 错题数: {}, 未解析题数: {}",
        latest_score,
        all_correct,
        feedback.len(),
        unknown
    );

    Some(WorkCheckResult {
        all_correct,
        feedback,
        score: latest_score,
        times: latest_times,
        unknown,
    })
}

/// 随机选择答案
///
/// 对应 Python random_answer()
fn random_answer(q_type: &str, options: &str) -> String {
    use rand::Rng;

    // judgement 不需要 options
    if q_type != "judgement" && options.is_empty() {
        return String::new();
    }

    match q_type {
        "single" => {
            let option_lines: Vec<&str> = options.split('\n').filter(|s| !s.is_empty()).collect();
            if option_lines.is_empty() {
                return String::new();
            }
            let idx = rand::thread_rng().gen_range(0..option_lines.len());
            option_lines[idx]
                .chars()
                .next()
                .map(|c| c.to_string())
                .unwrap_or_default()
        }
        "multiple" => {
            let option_list = match cut(options) {
                Some(list) => list,
                None => return String::new(),
            };

            if option_list.is_empty() {
                return String::new();
            }

            let available = option_list.len();
            // 至少选 2 个，最多选 min(4, available)
            let min_count = std::cmp::min(2, available);
            let max_count = std::cmp::min(4, available);
            let count = if min_count >= max_count {
                min_count
            } else {
                rand::thread_rng().gen_range(min_count..=max_count)
            };

            // 随机选择
            use rand::seq::SliceRandom;
            let mut indices: Vec<usize> = (0..available).collect();
            indices.shuffle(&mut rand::thread_rng());
            let selected: Vec<char> = indices[..count]
                .iter()
                .filter_map(|&i| option_list[i].chars().next())
                .collect();
            let mut sorted: Vec<char> = selected;
            sorted.sort();
            let answer: String = sorted.into_iter().collect();
            tracing::info!("随机选择 -> {}", answer);
            answer
        }
        "judgement" => {
            let choice = rand::random::<bool>();
            let answer = if choice { "true" } else { "false" };
            tracing::info!("随机选择 -> {}", answer);
            answer.to_string()
        }
        _ => String::new(),
    }
}

/// 决定提交模式
///
/// 对应 Python study_work() 中的 pyFlag 逻辑
fn determine_py_flag(tiku: &TikuManager, cover_rate: f64) -> String {
    if tiku.get_submit_flag() == "1" {
        // 配置为仅保存不提交
        tracing::info!("题库配置为仅保存，不提交");
        "1".to_string()
    } else {
        // 提交模式：总是提交（AI 大模型已启用，信任其答案质量）
        tracing::info!("章节检测题库覆盖率: {:.0}%，将直接提交", cover_rate);
        String::new()
    }
}

/// 组建提交表单
///
/// 对应 Python study_work() 中的表单组建逻辑
fn build_submit_form(
    questions_data: &QuestionsFormData,
    answer_map: &HashMap<String, String>,
    answer_source_map: &HashMap<String, String>,
    py_flag: &str,
) -> HashMap<String, String> {
    let mut form = questions_data.form_fields.clone();

    // 添加 pyFlag
    form.insert("pyFlag".to_string(), py_flag.to_string());

    // 重新生成 answerwqbid（排除被跳过的题目）
    let active_ids: Vec<&str> = questions_data
        .questions
        .iter()
        .filter(|q| {
            answer_source_map.get(&q.id).map(|s| s.as_str()) != Some("skip")
        })
        .map(|q| q.id.as_str())
        .collect();
    let answerwqbid = if active_ids.is_empty() {
        String::new()
    } else {
        format!("{},", active_ids.join(","))
    };
    form.insert("answerwqbid".to_string(), answerwqbid);

    // 添加每题的答案
    for q in &questions_data.questions {
        let source = answer_source_map
            .get(&q.id)
            .map(|s| s.as_str())
            .unwrap_or("random");

        // 跳过被标记为 skip 的题目（填空/简答 AI 失败）
        if source == "skip" {
            tracing::info!("跳过题目（未写入提交表单）: {}", q.title);
            continue;
        }

        let answer = answer_map.get(&q.id).cloned().unwrap_or_default();

        // 获取 answertype
        let answer_type = q
            .answer_field
            .get(&format!("answertype{}", q.id))
            .cloned()
            .unwrap_or_default();

        // 填空 / 简答：用 <p>...</p> 包裹答案以匹配 UEditor 富文本格式
        // 否则超星后台解析后会显示为空（参考 cxmooc-tools 修复 commit afe12b0）
        let needs_html_wrap = matches!(
            q.question_type,
            QuestionType::Completion | QuestionType::ShortAnswer
        );
        let format_answer = |raw: String| -> String {
            if !needs_html_wrap || raw.is_empty() {
                return raw;
            }
            // 多空答案以 \n 分隔，每空独立 <p>
            raw.split('\n')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(html_escape)
                .map(|s| format!("<p>{}</p>", s))
                .collect::<Vec<_>>()
                .join("")
        };

        if py_flag == "1" {
            // 保存模式：仅保存题库查到的答案，随机答案留空
            let final_answer = if source == "cover" {
                format_answer(answer)
            } else {
                String::new()
            };
            form.insert(format!("answer{}", q.id), final_answer);
        } else {
            // 提交模式：所有答案都填入
            form.insert(format!("answer{}", q.id), format_answer(answer));
        }

        form.insert(format!("answertype{}", q.id), answer_type);
    }

    form
}

/// 转义 HTML 特殊字符，避免破坏 UEditor 富文本结构
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// 提交答案
///
/// 对应 Python 最后的 POST 提交
async fn submit_work(
    client: &HttpClient,
    form_data: &HashMap<String, String>,
    py_flag: &str,
) -> Result<StudyResult, AppError> {
    let url = "https://mooc1.chaoxing.com/mooc-ans/work/addStudentWorkNew";
    let mode_name = if py_flag.is_empty() { "提交" } else { "保存" };

    let resp = client
        .client
        .post(url)
        .header("X-Requested-With", "XMLHttpRequest")
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .header("Origin", "https://mooc1.chaoxing.com")
        .header(
            "Accept",
            "application/json, text/javascript, */*; q=0.01",
        )
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .form(form_data)
        .send()
        .await?;

    if resp.status().as_u16() != 200 {
        let text = resp.text().await.unwrap_or_default();
        tracing::error!("{}答题失败 -> {}", mode_name, text);
        return Ok(StudyResult::Error);
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| AppError::Parse(e.to_string()))?;

    let status = json["status"].as_bool().unwrap_or(false);
    let msg = json["msg"].as_str().unwrap_or("未知");

    if status {
        tracing::info!("{}答题成功 -> {}", mode_name, msg);
        Ok(StudyResult::Success)
    } else {
        tracing::error!("{}答题失败 -> {}", mode_name, msg);
        Ok(StudyResult::Error)
    }
}

/// 将 QuestionType 转为字符串
fn question_type_to_str(qt: &QuestionType) -> &str {
    match qt {
        QuestionType::Single => "single",
        QuestionType::Multiple => "multiple",
        QuestionType::Completion => "completion",
        QuestionType::Judgement => "judgement",
        QuestionType::ShortAnswer => "shortanswer",
        QuestionType::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_subsequence() {
        assert!(is_subsequence("abc", "aXbYcZ"));
        assert!(is_subsequence("ac", "abc"));
        assert!(!is_subsequence("cb", "abc"));
        assert!(is_subsequence("", "abc"));
        assert!(is_subsequence("a", "a"));
    }

    #[test]
    fn test_clean_res() {
        let items = vec!["A选项内容".to_string(), "B".to_string()];
        let result = clean_res(&items);
        assert_eq!(result[0], "选项内容");
        // 单字符不清理
        assert_eq!(result[1], "B");
    }

    #[test]
    fn test_match_single_answer() {
        let options = "A 选项一\nB 选项二\nC 选项三";
        let answer = "选项二";
        let result = match_single_answer(answer, options);
        assert_eq!(result, "B");
    }

    #[test]
    fn test_match_multiple_answer() {
        let options = "A 选项一\nB 选项二\nC 选项三";
        let answer = "选项一\n选项三";
        let result = match_multiple_answer(answer, options);
        assert_eq!(result, "AC");
    }

    #[test]
    fn test_random_answer_single() {
        let options = "A 选项一\nB 选项二";
        let answer = random_answer("single", options);
        assert!(answer == "A" || answer == "B");
    }

    #[test]
    fn test_random_answer_judgement() {
        let answer = random_answer("judgement", "");
        assert!(answer == "true" || answer == "false");
    }

    #[test]
    fn test_determine_py_flag_submit() {
        let config = crate::models::config::AppConfig {
            tiku_submit: true,
            tiku_cover_rate: 0.8,
            ..Default::default()
        };
        let manager = TikuManager::from_config(&config);
        // submit=true 意味着直接提交（flag=""）
        assert_eq!(determine_py_flag(&manager, 90.0), "");
    }

    #[test]
    fn test_determine_py_flag_save_only() {
        let config = crate::models::config::AppConfig {
            tiku_submit: false,
            tiku_cover_rate: 0.8,
            ..Default::default()
        };
        let manager = TikuManager::from_config(&config);
        // submit=false 意味着仅保存（flag="1"）
        assert_eq!(determine_py_flag(&manager, 90.0), "1");
    }

    #[test]
    fn test_html_escape() {
        assert_eq!(html_escape("a & b"), "a &amp; b");
        assert_eq!(html_escape("<p>x</p>"), "&lt;p&gt;x&lt;/p&gt;");
        assert_eq!(html_escape("纯文本"), "纯文本");
        assert_eq!(html_escape("a\"b'c"), "a&quot;b&#39;c");
    }

    #[test]
    fn test_is_subsequence_case_insensitive() {
        assert!(is_subsequence("ABC", "axbycz"));
        assert!(is_subsequence("http", "HTTPS协议"));
    }

    #[test]
    fn test_best_option_by_similarity_and_radical_norm() {
        let options = vec!["A 大风车".to_string(), "B 小火车".to_string()];
        // 含康熙部首异体字 ⻛ / ⻋
        assert_eq!(best_option_by_similarity("大⻛⻋", &options, 0.8), "A");
    }

    #[test]
    fn test_normalize_answer_text_judgement_and_punct() {
        assert_eq!(normalize_answer_text("对"), "TRUE");
        assert_eq!(normalize_answer_text("true"), "TRUE");
        assert_eq!(normalize_answer_text("√"), "TRUE");
        assert_eq!(normalize_answer_text("错误"), "FALSE");
        assert_eq!(normalize_answer_text("false"), "FALSE");
        assert_eq!(normalize_answer_text("A. 选项内容。"), normalize_answer_text("选项内容"));
        assert_eq!(normalize_answer_text("AB"), "AB");
    }

    #[test]
    fn test_parse_work_record_list_mismatch_fallback() {
        let html = r#"<span class="viewNum">第1次</span><span class="viewNum">第2次</span><span class="viewScore">100分</span>"#;
        let records = parse_work_record_list(html);
        assert_eq!(records, vec![(1, 0.0), (2, 0.0)]);
    }

    #[test]
    fn test_parse_work_record_detail_variants_and_parse_ok() {
        let html = r#"
        <div class="TiMu singleQuesId" data="101">
            <span class="newZy_TItle">单选题</span>第一题</div>
            <span>我的答案：</span><div class="fl answerCon">A</div>
            <span>正确答案：</span><div class="fl answerCon">A</div>
        </div>
        <div class="TiMu singleQuesId" data="102">
            <span class="newZy_TItle">判断题</span>第二题</div>
            <span>我的答案：</span><span class="ans">对</span>
            <span>正确答案：</span><span class="ans">true</span>
        </div>
        <div class="TiMu singleQuesId" data="103">
            <span class="newZy_TItle">填空题</span>第三题</div>
            <div>未知页面结构</div>
        </div>
        "#;
        let detail = parse_work_record_detail(html);
        assert_eq!(detail.len(), 3);
        assert!(detail[0].parse_ok);
        assert_eq!(detail[0].my_answer, "A");
        assert!(detail[1].parse_ok);
        assert_eq!(normalize_answer_text(&detail[1].my_answer), normalize_answer_text(&detail[1].correct_answer));
        assert!(!detail[2].parse_ok);

        let (all_correct, feedback, unknown) = evaluate_work_detail(&detail);
        assert!(!all_correct);
        assert!(feedback.is_empty());
        assert_eq!(unknown, 1);
    }

    #[tokio::test]
    async fn test_study_work_skips_immediately_when_flag_is_set() {
        use crate::models::job::JobType;

        let config = crate::models::config::AppConfig {
            tiku_provider: "AI".to_string(),
            ai_endpoint: "http://127.0.0.1:9/v1".to_string(),
            ai_key: "sk-test".to_string(),
            ..Default::default()
        };
        let tiku = TikuManager::from_config(&config);
        tiku.mark_skip_subsequent_works();

        let client = HttpClient::new();
        let job = Job {
            job_type: JobType::Work,
            jobid: "work-123".to_string(),
            is_completed: false,
            name: "章节检测2".to_string(),
            otherinfo: String::new(),
            mid: String::new(),
            objectid: String::new(),
            aid: String::new(),
            jtoken: String::new(),
            enc: String::new(),
            play_time: 0,
            rt: String::new(),
            att_duration: String::new(),
            att_duration_enc: String::new(),
            video_face_capture_enc: String::new(),
            property: HashMap::new(),
            live_id: None,
            stream_name: None,
        };
        let job_info = JobInfo {
            knowledgeid: "k1".to_string(),
            ktoken: "kt".to_string(),
            cpi: "cpi".to_string(),
            ..Default::default()
        };

        let result = study_work(
            &client,
            "c1",
            "cl1",
            "cpi",
            &job,
            &job_info,
            &tiku,
            WorkRetryConfig::default(),
            None,
        )
        .await
        .unwrap();

        assert_eq!(result, StudyResult::Skipped);
        assert!(result.is_success());
    }
}
