def check_single(answer):
    if answer is None:
        return False

    text = str(answer).strip()
    if not text:
        return False

    # 单选选项文本中常见逗号、顿号、空格、斜杠、小数点、连字符等句内符号，不应据此判定为多选。
    # 仅在出现明显“多段答案”分隔符时，才判定为非单选。
    strong_delimiters = ["\n", "|", "#", "\t", "\r"]
    for sep in strong_delimiters:
        parts = [p.strip() for p in text.split(sep) if p.strip()]
        if len(parts) > 1:
            return False

    return True


def _strip_option_prefix(text: str) -> str:
    trimmed = text.strip()
    if len(trimmed) >= 2 and 'A' <= trimmed[0] <= 'Z':
        rest = trimmed[1:]
        if rest[0].isspace() or rest[0] in '.、:：)）':
            after = rest.lstrip(' \t.、:：)）').strip()
            if after:
                return after
    return trimmed


def _matches_single_option(answer: str, options) -> bool:
    if not answer or not options:
        return False
    ans = str(answer).strip()
    if not ans or '\n' in ans or '\r' in ans:
        return False

    if isinstance(options, list):
        lines = [str(o).strip() for o in options if str(o).strip()]
    else:
        lines = [o.strip() for o in str(options).splitlines() if o.strip()]
    if not lines:
        return False

    ans_lower = ans.lower()
    ans_stripped_lower = _strip_option_prefix(ans).lower()
    single_letter = ans if (len(ans) == 1 and ans.isalpha()) else None

    for line in lines:
        if single_letter and line[0].lower() == single_letter.lower():
            return True
        opt_lower = line.lower()
        opt_stripped_lower = _strip_option_prefix(line).lower()
        if ans_lower in (opt_lower, opt_stripped_lower) or ans_stripped_lower == opt_stripped_lower:
            return True
    return False


def check_multiple(answer):
    _t = cut(answer)
    if _t is not None and len(_t) > 0:
        return True
    return False


def check_judgement(answer, true_list, false_list):
    val = str(answer).strip().lower()
    if val in ['true', 't', '1', '对', '正确', '√', '是', 'yes', 'y'] or val in [x.lower() for x in true_list]:
        return 1
    elif val in ['false', 'f', '0', '错', '错误', '×', '否', 'no', 'n', '不对', '不正确'] or val in [x.lower() for x in
                                                                                                     false_list]:
        return 0
    else:
        return -1


def check_completion(answer):
    if len(answer) > 0:
        return True
    else:
        return False


def check_answer(answer, type, tiku, options=None):  # 只会写小杯代码，这里用个tiku感觉怪怪的，但先这么写着
    # 如果是手动模式或多题库回退包装器，直接信任
    # （手动模式豁免常规校验；回退包装器因其子题库在各自环节均已单独校验过，此处无需二次校验，以防二次过滤误杀）
    if getattr(tiku, 'is_manual', False) or getattr(tiku, 'skip_answer_validation', False):
        return True

    if type == 'single':
        if options and _matches_single_option(answer, options):
            return True
        if check_single(answer) and check_judgement(answer, tiku.true_list, tiku.false_list) == -1:
            return True
    elif type == 'multiple':
        if check_multiple(answer) and check_judgement(answer, tiku.true_list, tiku.false_list) == -1:
            return True
    elif type == 'completion':
        if check_completion(answer):
            return True
    elif type == 'judgement':
        if check_judgement(answer, tiku.true_list, tiku.false_list) != -1:
            return True
    else:  # 未知类型不匹配
        return True
    return False


def cut(answer):
    cut_char = [
        "\n",
        ",",
        "，",
        "|",
        "\r",
        "\t",
        "#",
        "*",
        "-",
        "_",
        "+",
        "@",
        "~",
        "/",
        "\\",
        ".",
        "&",
        " ",
        "、",
    ]
    if answer is None:
        return None

    answer = str(answer)
    for char in cut_char:
        if char not in answer:
            continue
        res = [opt.strip() for opt in answer.split(char) if opt.strip()]
        if res:
            return res
    stripped = answer.strip()
    return [stripped] if stripped else None
