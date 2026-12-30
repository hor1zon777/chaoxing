//! 答案检查与分割
//!
//! 精确复刻 Python answer_check.py 的逻辑：
//! - cut(): 使用 19 种分隔符依次尝试分割答案
//! - check_answer(): 根据题目类型验证答案有效性

/// 分割答案文本
///
/// 对应 Python: cut()
/// 按 19 种分隔符依次尝试，找到第一个能成功分割（产生多于 1 个非空部分）的分隔符即返回。
/// 若所有分隔符都无法产生多段，则返回原始答案作为单元素列表（trim 后为空则返回 None）。
pub fn cut(answer: &str) -> Option<Vec<String>> {
    let separators = [
        "\n", ",", "\u{ff0c}", // ，
        "|", "\r", "\t", "#", "*", "-", "_", "+", "@", "~", "/", "\\", ".", "&", " ",
        "\u{3001}", // 、
    ];

    for sep in &separators {
        if !answer.contains(sep) {
            continue;
        }
        let parts: Vec<String> = answer
            .split(sep)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            return Some(parts);
        }
    }

    let trimmed = answer.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(vec![trimmed])
    }
}

/// 检查答案是否有效
///
/// 对应 Python: check_answer()
/// 根据题目类型使用不同的验证规则
pub fn check_answer(
    answer: &str,
    q_type: &str,
    true_list: &[String],
    false_list: &[String],
) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return false;
    }
    match q_type {
        "single" => {
            check_single(trimmed) && check_judgement(trimmed, true_list, false_list) == -1
        }
        "multiple" => {
            check_multiple(trimmed) && check_judgement(trimmed, true_list, false_list) == -1
        }
        "completion" => check_completion(trimmed),
        "judgement" => check_judgement(trimmed, true_list, false_list) != -1,
        // 未知类型不做匹配检查
        _ => true,
    }
}

/// 结合题目原始选项检查答案是否有效
///
/// 对于单选题，若模型返回的单行文本能直接精确匹配到题目 options 中的某一个选项
/// （如选项本身就是“正确/错误”“1/0”或含“|/#”等符号），直接放行，避免误杀。
pub fn check_answer_with_options(
    answer: &str,
    q_type: &str,
    options: &str,
    true_list: &[String],
    false_list: &[String],
) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return false;
    }
    if q_type == "single" && matches_single_option(trimmed, options) {
        return true;
    }
    check_answer(trimmed, q_type, true_list, false_list)
}

/// 剥离选项开头的大写字母编号前缀（如 "A. 内容" / "B 内容" / "C、内容"）
fn strip_option_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_uppercase() {
        let rest = &trimmed[1..];
        let first = rest.chars().next().unwrap_or(' ');
        if first.is_whitespace() || matches!(first, '.' | '、' | ':' | '：' | ')' | '）') {
            let after = rest
                .trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, '.' | '、' | ':' | '：' | ')' | '）')
                })
                .trim();
            if !after.is_empty() {
                return after;
            }
        }
    }
    trimmed
}

/// 判断单行答案是否精确匹配题目 options 中的某一个选项（文本或单字母编号）
fn matches_single_option(answer: &str, options: &str) -> bool {
    let ans = answer.trim();
    if ans.is_empty() || ans.contains('\n') || ans.contains('\r') || options.trim().is_empty() {
        return false;
    }
    let ans_lower = ans.to_lowercase();
    let ans_stripped_lower = strip_option_prefix(ans).to_lowercase();
    let single_letter = if ans.len() == 1 {
        ans.chars().next().filter(|c| c.is_ascii_alphabetic())
    } else {
        None
    };

    for line in options.lines() {
        let line_trimmed = line.trim();
        if line_trimmed.is_empty() {
            continue;
        }
        if let Some(letter) = single_letter {
            if line_trimmed
                .chars()
                .next()
                .is_some_and(|first| first.eq_ignore_ascii_case(&letter))
            {
                return true;
            }
        }
        let opt_lower = line_trimmed.to_lowercase();
        let opt_stripped_lower = strip_option_prefix(line_trimmed).to_lowercase();
        if ans_lower == opt_lower
            || ans_lower == opt_stripped_lower
            || ans_stripped_lower == opt_stripped_lower
        {
            return true;
        }
    }
    false
}

/// 检查单选题答案
///
/// 对应 Python: check_single()
/// 单选选项内容本身常包含逗号、顿号、空格、斜杠、小数点、连字符等句内符号
/// （如“一次绕组烧毁，二次侧无电压”“电压表、电流表”“铁耗，铜耗”“220/36V”），
/// 不应据此判定为多选；仅在出现明确的多段答案分隔符时才判定为非单选。
fn check_single(answer: &str) -> bool {
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return false;
    }
    const STRONG_DELIMITERS: &[char] = &['\n', '\r', '\t', '|', '#'];
    for sep in STRONG_DELIMITERS {
        let parts = trimmed
            .split(*sep)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .count();
        if parts > 1 {
            return false;
        }
    }
    true
}

/// 检查多选题答案
///
/// 对应 Python: check_multiple()
/// 要求 cut 后至少有 1 个部分
fn check_multiple(answer: &str) -> bool {
    match cut(answer) {
        Some(parts) if !parts.is_empty() => true,
        _ => false,
    }
}

/// 检查填空题答案
///
/// 对应 Python: check_completion()
/// 答案非空即有效
fn check_completion(answer: &str) -> bool {
    !answer.is_empty()
}

/// 检查判断题答案
///
/// 对应 Python: check_judgement()
/// 返回: 1=true, 0=false, -1=无法判断
pub fn check_judgement(answer: &str, true_list: &[String], false_list: &[String]) -> i32 {
    const BUILTIN_TRUE: &[&str] = &["true", "t", "1", "对", "正确", "√", "是", "yes", "y"];
    const BUILTIN_FALSE: &[&str] = &[
        "false",
        "f",
        "0",
        "错",
        "错误",
        "×",
        "x",
        "否",
        "no",
        "n",
        "不对",
        "不正确",
    ];

    let val = answer.trim().to_lowercase();
    if BUILTIN_TRUE.contains(&val.as_str())
        || true_list.iter().any(|t| t.trim().to_lowercase() == val)
    {
        return 1;
    }
    if BUILTIN_FALSE.contains(&val.as_str())
        || false_list.iter().any(|f| f.trim().to_lowercase() == val)
    {
        return 0;
    }
    -1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_true_list() -> Vec<String> {
        vec![
            "正确".to_string(),
            "对".to_string(),
            "\u{221a}".to_string(), // √
            "是".to_string(),
        ]
    }

    fn default_false_list() -> Vec<String> {
        vec![
            "错误".to_string(),
            "错".to_string(),
            "\u{00d7}".to_string(), // ×
            "否".to_string(),
            "不对".to_string(),
            "不正确".to_string(),
        ]
    }

    // ========== cut() 测试 ==========

    #[test]
    fn test_cut_newline() {
        let result = cut("答案A\n答案B").unwrap();
        assert_eq!(result, vec!["答案A", "答案B"]);
    }

    #[test]
    fn test_cut_comma() {
        let result = cut("答案A,答案B,答案C").unwrap();
        assert_eq!(result, vec!["答案A", "答案B", "答案C"]);
    }

    #[test]
    fn test_cut_chinese_comma() {
        let result = cut("答案A\u{ff0c}答案B").unwrap();
        assert_eq!(result, vec!["答案A", "答案B"]);
    }

    #[test]
    fn test_cut_pipe() {
        let result = cut("A|B|C").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_tab() {
        let result = cut("答案A\t答案B").unwrap();
        assert_eq!(result, vec!["答案A", "答案B"]);
    }

    #[test]
    fn test_cut_hash() {
        let result = cut("A#B#C").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_star() {
        let result = cut("A*B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_dash() {
        let result = cut("A-B-C").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_underscore() {
        let result = cut("A_B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_plus() {
        let result = cut("A+B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_at() {
        let result = cut("A@B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_tilde() {
        let result = cut("A~B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_slash() {
        let result = cut("A/B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_backslash() {
        let result = cut("A\\B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_dot() {
        let result = cut("A.B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_ampersand() {
        let result = cut("A&B").unwrap();
        assert_eq!(result, vec!["A", "B"]);
    }

    #[test]
    fn test_cut_space() {
        let result = cut("A B C").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_chinese_dunhao() {
        let result = cut("A\u{3001}B\u{3001}C").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_single_answer() {
        let result = cut("单个答案").unwrap();
        assert_eq!(result, vec!["单个答案"]);
    }

    #[test]
    fn test_cut_none_for_empty() {
        assert!(cut("").is_none());
    }

    #[test]
    fn test_cut_none_for_whitespace() {
        assert!(cut("   ").is_none());
    }

    #[test]
    fn test_cut_trims_parts() {
        let result = cut(" A , B , C ").unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_cut_priority_newline_over_comma() {
        // 包含 \n 和 , 时，优先按 \n 分割
        let result = cut("A,1\nB,2").unwrap();
        assert_eq!(result, vec!["A,1", "B,2"]);
    }

    // ========== check_answer() 测试 ==========

    #[test]
    fn test_check_answer_empty() {
        assert!(!check_answer("", "single", &default_true_list(), &default_false_list()));
    }

    #[test]
    fn test_check_single_valid() {
        assert!(check_answer(
            "选项A的内容",
            "single",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_single_allows_in_option_punctuation_and_spaces() {
        let tl = default_true_list();
        let fl = default_false_list();
        for ans in [
            "一次绕组烧毁，二次侧无电压",
            "电压表、电流表",
            "铁耗，铜耗",
            "电压表 电流表",
            "铁耗/铜耗",
            "220/36伏",
            "0.85",
            "-90度",
            "R1+R2",
        ] {
            assert!(
                check_answer(ans, "single", &tl, &fl),
                "单选题选项内含常见标点/空格不应被误判为多选: {}",
                ans
            );
        }
    }

    #[test]
    fn test_check_single_with_options_allows_exact_option_even_if_judgement_word_or_pipe() {
        let tl = default_true_list();
        let fl = default_false_list();
        assert!(check_answer_with_options(
            "正确",
            "single",
            "A 正确\nB 错误",
            &tl,
            &fl
        ));
        assert!(check_answer_with_options(
            "1",
            "single",
            "A 0\nB 1\nC 2",
            &tl,
            &fl
        ));
        assert!(check_answer_with_options(
            "a | b",
            "single",
            "A a | b\nB a & b",
            &tl,
            &fl
        ));
        // 选项里没有“正确”时，仍应拒绝误返回判断题关键词
        assert!(!check_answer_with_options(
            "正确",
            "single",
            "A 光合作用\nB 呼吸作用",
            &tl,
            &fl
        ));
        // 仍拒绝多行多选答案
        assert!(!check_answer_with_options(
            "光合作用\n呼吸作用",
            "single",
            "A 光合作用\nB 呼吸作用",
            &tl,
            &fl
        ));
    }

    #[test]
    fn test_check_single_rejects_judgement_answer() {
        // 单选题答案如果恰好是判断题的关键词，应该被拒绝
        assert!(!check_answer(
            "正确",
            "single",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_single_rejects_multiple_parts() {
        // cut("A\nB") 会产生 2 个部分，不是单选
        assert!(!check_answer(
            "A\nB",
            "single",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_multiple_valid() {
        assert!(check_answer(
            "选项A\n选项B",
            "multiple",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_multiple_rejects_judgement_answer() {
        assert!(!check_answer(
            "正确",
            "multiple",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_judgement_true() {
        assert!(check_answer(
            "正确",
            "judgement",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_judgement_false() {
        assert!(check_answer(
            "错误",
            "judgement",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_judgement_unknown() {
        assert!(!check_answer(
            "不知道",
            "judgement",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_completion_valid() {
        assert!(check_answer(
            "填空内容",
            "completion",
            &default_true_list(),
            &default_false_list()
        ));
    }

    #[test]
    fn test_check_unknown_type_always_valid() {
        assert!(check_answer(
            "任意答案",
            "shortanswer",
            &default_true_list(),
            &default_false_list()
        ));
    }

    // ========== check_judgement() 直接测试 ==========

    #[test]
    fn test_check_judgement_returns_1_for_true() {
        assert_eq!(check_judgement("对", &default_true_list(), &default_false_list()), 1);
    }

    #[test]
    fn test_check_judgement_returns_0_for_false() {
        assert_eq!(check_judgement("错", &default_true_list(), &default_false_list()), 0);
    }

    #[test]
    fn test_check_judgement_returns_neg1_for_unknown() {
        assert_eq!(
            check_judgement("随便", &default_true_list(), &default_false_list()),
            -1
        );
    }

    #[test]
    fn test_check_judgement_trims_whitespace() {
        assert_eq!(
            check_judgement(" 正确 ", &default_true_list(), &default_false_list()),
            1
        );
    }
}
