"""Exact Python port of the Rust `knowledge::tokenize_text` (zh-pre-1).

Both the index builder and query side must use the same deterministic tokens.
Any change here requires bumping the tokenizer version in both Rust and Python.
"""

DOMAIN_TERMS = [
    "充满度",
    "圆管",
    "最小设计流速",
    "自清流速",
    "最大设计流速",
    "事故供水",
    "事故工况",
    "有效供水保障率",
    "检查井",
    "溢流",
    "道路积水",
    "积水深度",
    "服务水压",
    "工作压力",
    "设计流速",
    "最小流速",
    "水质连续性",
    "连续性误差",
    "重力流",
    "污水管道",
    "给水管道",
    "排水管道",
    "表注",
    "强条",
    "强制性条文",
    "地方差异",
    "条文说明",
]

TOKENIZER_VERSION = "zh-pre-1"


def normalize_units(text):
    mapped = []
    for ch in text:
        if ch == "³":
            mapped.append("3")
        elif ch == "²":
            mapped.append("2")
        elif ch == "／":
            mapped.append("/")
        elif ch == "　":
            mapped.append(" ")
        else:
            mapped.append(ch)
    lowered = "".join(mapped).lower()
    chars = list(lowered)
    out = []
    index = 0
    while index < len(chars):
        ch = chars[index]
        if ch == "d" and index + 1 < len(chars) and chars[index + 1] == "n":
            out.append("d")
            out.append("n")
            index += 2
            while index < len(chars) and chars[index] == " ":
                index += 1
            continue
        if ch == " ":
            previous = out[-1] if out else None
            nxt = None
            for candidate in chars[index + 1 :]:
                if candidate != " ":
                    nxt = candidate
                    break
            if previous == "/" or nxt == "/":
                index += 1
                continue
        out.append(ch)
        index += 1
    return "".join(out)


def is_cjk(ch):
    code = ord(ch)
    return (
        0x3400 <= code <= 0x4DBF
        or 0x4E00 <= code <= 0x9FFF
        or 0xF900 <= code <= 0xFAFF
    )


def is_ascii_token_char(ch):
    return (ch.isascii() and ch.isalnum()) or ch in "/.-_%+"


def normalize_ascii_token(raw):
    lowered = raw.lower()
    if lowered.startswith("dn"):
        rest = lowered[2:]
        if rest.endswith("mm"):
            rest = rest[:-2]
        if rest and all(ch.isascii() and ch.isdigit() for ch in rest):
            return "dn" + rest
    cleaned = "".join(
        ch for ch in lowered if ch.isascii() and ch.isalnum()
    )
    if not cleaned:
        return None
    return cleaned


def tokenize_text(text):
    normalized = normalize_units(text)
    tokens = []
    seen = set()

    def push(token):
        if token and token not in seen:
            seen.add(token)
            tokens.append(token)

    chars = list(normalized)
    index = 0
    while index < len(chars):
        ch = chars[index]
        if is_cjk(ch):
            start = index
            while index < len(chars) and is_cjk(chars[index]):
                index += 1
            run = chars[start:index]
            for single in run:
                push(single)
            for i in range(len(run) - 1):
                push("".join(run[i : i + 2]))
            for i in range(len(run) - 2):
                push("".join(run[i : i + 3]))
        elif is_ascii_token_char(ch):
            start = index
            while index < len(chars) and is_ascii_token_char(chars[index]):
                index += 1
            raw = "".join(chars[start:index])
            token = normalize_ascii_token(raw)
            if token is not None:
                push(token)
        else:
            index += 1

    for term in DOMAIN_TERMS:
        if term in normalized:
            push(term)
    return tokens


def indexed_text_for_clause(clause):
    return " ".join(
        [
            clause.get("standard_code", ""),
            clause.get("clause_no", ""),
            clause.get("title", ""),
            clause.get("summary", ""),
            clause.get("explanation_summary", ""),
            clause.get("table_note", ""),
        ]
    )


def fts_query_for(query):
    tokens = tokenize_text(query)
    if not tokens:
        return None
    terms = ['"' + token.replace('"', '""') + '"' for token in tokens]
    return " AND ".join(terms)
