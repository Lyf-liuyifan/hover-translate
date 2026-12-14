"""Build a compact local dictionary from ECDICT (MIT).

Download ecdict.csv from https://github.com/skywind3000/ECDICT and run:

    python scripts/build_ecdict.py path/to/ecdict.csv
"""

from __future__ import annotations

import csv
import gzip
import os
import re
import sys
from pathlib import Path

csv.field_size_limit(10_000_000)

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "src-tauri" / "assets" / "ecdict.tsv.gz"

WORD_RE = re.compile(r"^[A-Za-z][A-Za-z'\-]{1,31}$")
HAN = re.compile(r"[\u4e00-\u9fff]")
POS_RE = re.compile(r"^(?:[A-Za-z][A-Za-z-]{0,12}\.\s*)+")
NET_RE = re.compile(r"^\[网络\]\s*")
GRAMMAR_RE = re.compile(
    r"(过去式|过去分词|现在分词|现在式|现在时|第三人称单数|第三人称|第二人称|第一人称|复数|单数|比较级|最高级|原型|原形|形式|或|和)"
)
POS_CODE = {
    "n": "n.",
    "v": "v.",
    "j": "adj.",
    "a": "art.",
    "r": "adv.",
    "d": "det.",
    "i": "int.",
    "p": "prep.",
    "c": "conj.",
    "u": "pron.",
    "m": "num.",
    "t": "art.",
    "x": "aux.",
    "e": "int.",
}
EXCHANGE_KEYS = ("p", "d", "i", "3", "r", "t", "s")
# BNC / contemporary frequency rank. Lower is more common. 0 means unknown.
FREQ_LIMIT = 50000


def to_int(value: str) -> int:
    try:
        return int(value)
    except (TypeError, ValueError):
        return 0


def clean_field(value: str) -> str:
    return (
        value.replace("\t", " ")
        .replace("\n", " ")
        .replace("\r", " ")
        .replace("\x1f", " ")
        .strip()
    )


def clean_ipa(value: str) -> str:
    text = clean_field(value).strip("/[]\" ")
    text = text.lstrip(",").replace("'", "ˈ").strip()
    if not text or HAN.search(text) or len(text) > 48:
        return ""
    return text


def is_common(row: dict[str, str]) -> bool:
    if (row.get("tag") or "").strip():
        return True
    if (row.get("oxford") or "").strip() in {"1", "true", "True"}:
        return True
    if to_int(row.get("collins") or "0") >= 1:
        return True
    bnc = to_int(row.get("bnc") or "0")
    frq = to_int(row.get("frq") or "0")
    return (0 < bnc <= FREQ_LIMIT) or (0 < frq <= FREQ_LIMIT)


def rank_of(row: dict[str, str]) -> int:
    scores = [
        n
        for n in (to_int(row.get("bnc") or "0"), to_int(row.get("frq") or "0"))
        if n > 0
    ]
    return min(scores) if scores else 10**9


def strip_notes(text: str) -> str:
    return re.sub(r"（[^）]*）|\([^)]*\)", "", text)


def is_morph_line(line: str) -> bool:
    core = POS_RE.sub("", strip_notes(line)).strip(" ,，;；")
    match = re.match(r"^[A-Za-z][A-Za-z'\-]*的", core)
    if not match:
        return False
    rest = GRAMMAR_RE.sub("", core[match.end() :])
    rest = re.sub(r"[\s,，、；;]", "", rest)
    return len(HAN.findall(rest)) <= 1


def lemma_from_text(text: str) -> str | None:
    normalized = (text or "").replace("\\n", "\n")
    for raw in normalized.splitlines():
        if not is_morph_line(raw):
            continue
        core = POS_RE.sub("", strip_notes(raw)).strip()
        match = re.match(r"^([A-Za-z][A-Za-z'\-]*)的", core)
        if match and WORD_RE.match(match.group(1)):
            return match.group(1).lower()
    return None


def lemma_from_exchange(value: str) -> str | None:
    for part in (value or "").split("/"):
        if part.startswith("0:"):
            word = part[2:].strip().lower()
            if WORD_RE.match(word):
                return word
    return None


def shorten(body: str, limit: int = 72) -> str:
    if len(body) <= limit:
        return body
    cut = body[:limit]
    for sep in ("；", "，", ",", "、"):
        idx = cut.rfind(sep)
        if idx >= 18:
            return cut[:idx]
    return cut.rstrip("；，,、 ") + "…"


def parse_translation(text: str) -> tuple[list[str], list[str]]:
    pos: list[str] = []
    senses: list[str] = []
    normalized = (text or "").replace("\\n", "\n").replace("\\r", "")
    for raw in normalized.splitlines():
        line = raw.strip()
        if not line or line.startswith("[") or not HAN.search(line) or is_morph_line(line):
            continue
        line = NET_RE.sub("", line).strip()
        matched = POS_RE.match(line)
        body = line
        if matched:
            labels = [
                part.strip()
                for part in matched.group(0).replace(" ", "").split(".")
                if part.strip()
            ]
            for label in labels:
                pretty = label if label.endswith(".") else f"{label}."
                pretty = {"a.": "adj.", "ad.": "adv."}.get(pretty, pretty)
                if pretty not in pos:
                    pos.append(pretty)
            body = line[matched.end() :].strip()
        body = re.sub(r"（[^）]*[A-Za-z的][^）]*）|\([^)]*[A-Za-z的][^)]*\)", "", body)
        body = re.sub(r"^\(=[^)]*\)\s*", "", body)
        body = shorten(clean_field(body).strip(" ,，;；"))
        if not body or is_morph_line(body) or not HAN.search(body):
            continue
        if body not in senses:
            senses.append(body)
        if len(senses) >= 3:
            break
    return pos[:4], senses[:3]


def pos_from_column(value: str) -> list[str]:
    found: list[str] = []
    for part in (value or "").split("/"):
        code = part.split(":", 1)[0].strip().lower()
        label = POS_CODE.get(code)
        if label and label not in found:
            found.append(label)
    return found[:4]


def exchange_forms(value: str) -> list[str]:
    forms: list[str] = []
    for part in (value or "").split("/"):
        if ":" not in part:
            continue
        key, raw = part.split(":", 1)
        if key not in EXCHANGE_KEYS:
            continue
        word = raw.strip().lower()
        if WORD_RE.match(word) and word not in forms:
            forms.append(word)
    return forms


def main() -> None:
    default_src = Path(os.environ.get("TEMP", "/tmp")) / "ecdict" / "ecdict.csv"
    src = Path(sys.argv[1]) if len(sys.argv) > 1 else default_src
    words: dict[str, dict] = {}
    pending: list[tuple[str, list[str], int]] = []
    with src.open(encoding="utf-8-sig", newline="") as handle:
        reader = csv.DictReader(handle)
        for row in reader:
            word = (row.get("word") or "").strip()
            if not WORD_RE.match(word):
                continue
            key = word.lower()
            translation = row.get("translation") or ""
            pos, senses = parse_translation(translation)
            if senses and is_common(row):
                record = {
                    "word": key,
                    "ipa": clean_ipa(row.get("phonetic") or ""),
                    "pos": pos or pos_from_column(row.get("pos") or ""),
                    "senses": senses,
                    "forms": exchange_forms(row.get("exchange") or ""),
                    "rank": rank_of(row),
                }
                prev = words.get(key)
                score = (record["rank"], -len(record["senses"]))
                if prev is None or score < prev["score"]:
                    record["score"] = score
                    words[key] = record
                continue
            lemmas: list[str] = []
            for lemma in (
                lemma_from_exchange(row.get("exchange") or ""),
                lemma_from_text(translation),
            ):
                if lemma and lemma not in lemmas:
                    lemmas.append(lemma)
            if lemmas:
                pending.append((key, lemmas, rank_of(row)))

    redirects: dict[str, tuple[str, int]] = {}

    def add_redirect(form: str, lemma: str, rank: int) -> None:
        if form == lemma or form in words or lemma not in words:
            return
        prev = redirects.get(form)
        if prev is None or (rank, lemma) < (prev[1], prev[0]):
            redirects[form] = (lemma, rank)

    for key, record in words.items():
        for form in record["forms"]:
            add_redirect(form, key, record["rank"])
    for form, lemmas, rank in pending:
        for lemma in lemmas:
            if lemma in words:
                add_redirect(form, lemma, rank)
                break

    lines: list[str] = []
    for key in sorted(words):
        record = words[key]
        pos = ",".join(record["pos"])
        senses = "\x1f".join(record["senses"])
        lines.append(f"{key}\t{record['ipa']}\t{pos}\t{senses}")
    for form in sorted(redirects):
        lines.append(f"{form}\t@{redirects[form][0]}")

    payload = ("\n".join(lines) + "\n").encode("utf-8")
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("wb") as raw:
        with gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, compresslevel=9) as gz:
            gz.write(payload)

    print(f"headwords {len(words)}")
    print(f"redirects {len(redirects)}")
    print(f"raw {len(payload)} gzip {OUT.stat().st_size} -> {OUT}")
    for sample in (
        "the",
        "run",
        "running",
        "ran",
        "went",
        "going",
        "is",
        "are",
        "am",
        "was",
        "were",
        "been",
        "has",
        "does",
        "apple",
        "serendipity",
        "don't",
        "beautiful",
    ):
        if sample in words:
            item = words[sample]
            print(f"  {sample}: {item['ipa']} {item['pos']} {item['senses']}")
        elif sample in redirects:
            lemma = redirects[sample][0]
            item = words[lemma]
            print(f"  {sample} -> {lemma}: {item['senses']}")
        else:
            print(f"  {sample}: MISSING")


if __name__ == "__main__":
    main()
