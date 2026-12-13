#!/usr/bin/env python3
"""探测 era 清单里每个游戏的「打印文本」语言比例。

产出 `src-tauri/fixtures/catalog/lang.json`：条目 id → 四类脚本的行计数
（zh / ja / en / ko）。分级（已汉化 / 大部分汉化 / 少部分汉化 / 日语版 …）不在
这里做，留给 Rust 的 `catalog::classify_lang` —— 阈值只有一处，改一处就全变。

为什么不在运行时探测：一百多个条目、每个要拉十来份 ERB，第一屏等半分钟不值得。
这些仓和人都是慢变量，做成表跟着版本走，清单照样秒开；新仓没表就给不出标签，
不猜。

采样只读远程 zip 的目录区和少量条目（HTTP Range，CDN 支持 206），不下整包。

用法：
    python3 tools/lang-probe.py
"""
import concurrent.futures
import datetime
import json
import os
import re
import struct
import sys
import time
import urllib.parse
import urllib.request
import zlib

UA = "baka-launcher/0.1 (+https://github.com/Poboking/baka-launcher)"
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "src-tauri", "fixtures", "catalog", "lang.json")

SERIES = ("touhou", "doujin", "original")
GITGUD = "https://gitgud.io"
GITGUD_GROUPS = (45718, 8167, 157913, 67163)
GITHUB_GAMES = [
    ("syf097/ErArk", "main"),
    ("fubuki11/era-Koumakan-protoNTR-Flow", "main"),
    ("DeusSeuca/eratohok", "main"),
]
# 只放根目录就有 emuera exe + ERB/ 的仓；`check_github()` 会再验一遍。
SNAKE_PROJECT = 28180  # era-games-zh/touhou/eratw-sub-modding

MAX_FILES = 10      # 每个条目最多读几份 ERB
MAX_BYTES = 200_000  # 单份 ERB 只读多少字节
MAX_LINES = 800

HAN = ((0x4E00, 0x9FFF), (0x3400, 0x4DBF), (0xF900, 0xFAFF))
KANA = ((0x3040, 0x309F), (0x30A0, 0x30FF), (0xFF66, 0xFF9D))
HANGUL = ((0xAC00, 0xD7A3), (0x1100, 0x11FF), (0x3130, 0x318F))


def fetch(url, headers=None):
    # URL 里有 CJK / 西里尔（eratohoЯeverse、中文 zip 名）；http.client 只吃 ASCII。
    url = urllib.parse.quote(url, safe=":/?=&%#[]@!$'()*+,;")
    # erag 的站与 CDN 会偶发超时（实测三次里有一次 15 s 无响应）。单次失败就当
    # 「这个游戏没有语言」会静默丢一半条目，所以这里必须退避重试。
    last = None
    for attempt in range(3):
        req = urllib.request.Request(url)
        req.add_header("User-Agent", UA)
        req.add_header("Accept-Encoding", "identity")
        for key, value in (headers or {}).items():
            req.add_header(key, value)
        try:
            with urllib.request.urlopen(req, timeout=30) as response:
                return response.read(), dict(response.headers)
        except Exception as exc:  # URLError / TimeoutError / 连接被重置
            last = exc
            time.sleep(1.5 * (attempt + 1))
    raise last


def fetch_json(url, headers=None):
    body, _ = fetch(url, headers or {"Accept": "application/json"})
    return json.loads(body)


def slug(raw):
    out, dash = "", False
    for ch in raw:
        if ch.isascii() and ch.isalnum():
            out += ch.lower()
            dash = False
        elif not dash and out:
            out += "-"
            dash = True
    return out.strip("-")


def decode(raw):
    for codec in ("utf-8", "cp932", "cp949", "euc-kr"):
        try:
            return raw.decode(codec)
        except (UnicodeDecodeError, LookupError):
            continue
    return raw.decode("utf-8", "ignore")


def in_range(code, table):
    return any(lo <= code <= hi for lo, hi in table)


MACRO = re.compile(r"%[^%]*%")
BRACE = re.compile(r"\{[^{}]*\}")
TAG = re.compile(r"<[^<>]*>")


def natural(raw):
    """剥掉 %变量%、{插值}、<html>：这些是格式串，不是给玩家看的话。
    不剥的话，`"◆%CALLNAME:MASTER%"` 这种满屏 ASCII 的模板会被当成英文句子。"""
    for pattern in (MACRO, BRACE, TAG):
        raw = pattern.sub(" ", raw)
    return raw


def classify_literal(raw):
    text = natural(raw)
    han = kana = hangul = latin = 0
    for ch in text:
        code = ord(ch)
        if in_range(code, HANGUL):
            hangul += 1
        elif in_range(code, KANA):
            kana += 1
        elif in_range(code, HAN):
            han += 1
        elif ("a" <= ch <= "z") or ("A" <= ch <= "Z"):
            latin += 1
    if hangul >= 2 and hangul > kana:
        return "ko"
    # 日文必然假名与汉字混排；中文里的假名只会出现在人名/专名上，占比很低。
    if kana >= 2 and kana * 3 >= han:
        return "ja"
    if han >= 1:
        return "zh"
    # 纯拉丁：带空格的才算句子。`ERA_TW`、`MASTER` 这类是标识符。
    if latin >= 6 and " " in text.strip():
        return "en"
    return None


PRINT_CALL = re.compile(r"^\s*(?:PRINT[A-Z]*|MES[A-Z]*)\s+(.*)$", re.I)


def literals(line):
    """一行 ERB 里会被打印出来的字符串。注释在引号外就开始，别把注释算进比例。

    era 的台词大多**不带引号**：`PRINTFORMW 【早上好】`、`PRINTL うふふ`。
    早先只抓 `"..."`，于是日式口上（「」包裹、或者裸文本）一条都抓不到 ——
    整包被记成零，标签全丢。所以先剥出 PRINT/MES 之后的载荷，再去引号。
    """
    code, in_quote, quote = [], False, ""
    for ch in line:
        if in_quote:
            code.append(ch)
            if ch == quote:
                in_quote = False
            continue
        if ch in "\"'":
            in_quote, quote = True, ch
            code.append(ch)
        elif ch == ";":
            break
        else:
            code.append(ch)
    code = "".join(code)
    call = PRINT_CALL.match(code)
    if not call:
        return re.findall(r'"([^"\r\n]*)"', code)
    payload = call.group(1).strip()
    quoted = re.findall(r'"([^"\r\n]*)"', payload)
    if quoted:
        return quoted
    # 裸载荷：整段就是台词，除开括号引号（「」と『』也一并剥掉）。
    return [payload.strip('「」『』"\'') or payload]


def count_text(text, counts):
    for line in text.splitlines()[:MAX_LINES]:
        if not any(k in line.upper() for k in ("PRINT", "MES")):
            continue
        for lit in literals(line):
            kind = classify_literal(lit)
            if kind:
                counts[kind] += 1
    return counts


def new_counts():
    return {"zh": 0, "ja": 0, "en": 0, "ko": 0}


def pick(names, limit=MAX_FILES):
    if len(names) <= limit:
        return names
    step = len(names) / limit
    return [names[int(i * step)] for i in range(limit)]


def erb_names(names):
    return sorted(name for name in names if name.lower().endswith(".erb"))


# --------------------------- 远程 zip 随机读（CDN） ---------------------------

def zip_total(url):
    body, headers = fetch(url, {"Range": "bytes=0-0"})
    match = re.search(r"/(\d+)$", headers.get("content-range", ""))
    return int(match.group(1)) if match else len(body)


def read_range(url, start, length):
    body, _ = fetch(url, {"Range": f"bytes={start}-{start + length - 1}"})
    return body


def zip_entries(url):
    total = zip_total(url)
    tail = read_range(url, max(0, total - 65558), min(total, 65558))
    eocd = tail.rfind(b"PK\x05\x06")
    if eocd < 0:
        return None
    count = struct.unpack("<H", tail[eocd + 10 : eocd + 12])[0]
    size = struct.unpack("<I", tail[eocd + 12 : eocd + 16])[0]
    offset = struct.unpack("<I", tail[eocd + 16 : eocd + 20])[0]
    if size == 0 or size > 8_000_000 or offset >= 0xFFFFFFF0:
        # zip64：目录偏移写的是 0xFFFFFFFF，照这个值去 Range 等于申请下整包。
        return None
    cd = read_range(url, offset, size)
    entries, pos = [], 0
    for _ in range(count):
        if pos + 46 > len(cd) or cd[pos : pos + 4] != b"PK\x01\x02":
            break
        method = struct.unpack("<H", cd[pos + 10 : pos + 12])[0]
        csize = struct.unpack("<I", cd[pos + 20 : pos + 24])[0]
        name_len, extra_len, comment_len = struct.unpack("<HHH", cd[pos + 28 : pos + 34])
        local = struct.unpack("<I", cd[pos + 42 : pos + 46])[0]
        name = cd[pos + 46 : pos + 46 + name_len].decode("utf-8", "ignore")
        entries.append({"name": name, "method": method, "size": csize, "local": local})
        pos += 46 + name_len + extra_len + comment_len
    return entries


def zip_read(url, entry):
    header = read_range(url, entry["local"], 30 + 4096)
    name_len, extra_len = struct.unpack("<HH", header[26:30])
    start = entry["local"] + 30 + name_len + extra_len
    data = read_range(url, start, entry["size"])
    if entry["method"] == 0:
        return data
    if entry["method"] == 8:
        return zlib.decompressobj(-15).decompress(data, MAX_BYTES)
    return b""


def probe_zip(url):
    entries = zip_entries(url)
    if not entries:
        return None
    # 台词在哪：大文件里（KOJO / TALK / 口上）。按名字均匀取样会专挑到小工具脚本，
    # 一个游戏只剩四行文本 —— 那就是 49 个条目探不出东西的真正原因。
    candidates = [
        e for e in entries
        if e["name"].lower().endswith(".erb") and e["size"] <= MAX_BYTES * 6
    ]
    candidates.sort(key=lambda e: e["size"], reverse=True)
    counts = new_counts()
    read = 0
    for entry in candidates[:MAX_FILES]:
        try:
            count_text(decode(zip_read(url, entry)), counts)
            read += 1
        except Exception:
            continue
    # 一份都没读到（网络抖动、条目全被 zip64 防护挡掉）时返回 None，
    # 让这一格留空而不是记成「零中文」——空着比错标一个语言诚实。
    return counts if read else None


# ------------------------------- gitgud -------------------------------

def gitgud_groups():
    for group in GITGUD_GROUPS:
        url = (
            f"{GITGUD}/api/v4/groups/{group}/projects"
            "?include_subgroups=true&per_page=100&order_by=last_activity_at"
        )
        try:
            yield from fetch_json(url)
        except Exception as exc:
            print(f"  组 {group} 取不到：{exc}", file=sys.stderr)


def gitgud_tree(project_id, branch, path="ERB", recursive=False):
    out = []
    pages = 10 if recursive else 3
    for page in range(1, pages + 1):
        url = (
            f"{GITGUD}/api/v4/projects/{project_id}/repository/tree"
            f"?path={urllib.parse.quote(path)}&per_page=100&page={page}"
            f"&ref={urllib.parse.quote(branch)}"
            + ("&recursive=true" if recursive else "")
        )
        try:
            chunk = fetch_json(url)
        except Exception:
            break
        if not chunk:
            break
        out.extend(chunk)
        if len(chunk) < 100:
            break
    return out


def gitgud_raw(project_id, path, branch):
    enc = urllib.parse.quote(path, safe="")
    url = (
        f"{GITGUD}/api/v4/projects/{project_id}/repository/files/{enc}/raw"
        f"?ref={urllib.parse.quote(branch)}"
    )
    body, _ = fetch(url)
    return body[:MAX_BYTES]


def probe_gitgud(project_id, branch):
    # 目录里的 ERB 常常是「ERB/ -> 一堆子目录 -> 台词文件」，只列一层只能拿到目录名，
    # 一个 .erb 都取不到 —— 那 27 个 gg- 条目就是这么丢的。这里递归列，大小写两种都试。
    names = []
    for path in ("ERB", "erb"):
        names += [
            item["path"]
            for item in gitgud_tree(project_id, branch, path, recursive=True)
            if item.get("type") == "blob" and item["path"].lower().endswith(".erb")
        ]
    names = sorted(set(names))
    if not names:
        return None
    counts = new_counts()
    read = 0
    for name in pick(names):
        try:
            count_text(decode(gitgud_raw(project_id, name, branch)), counts)
            read += 1
        except Exception:
            continue
    return counts if read else None


# ------------------------------- github -------------------------------
# GitHub 的 contents/tree 接口匿名限流（60 次/小时），探一批就 403。这里干脆下整包
# 再看 ERB —— 三个整合仓都只有几 MB，比被限流可靠。

def probe_github(repo, branch):
    url = (
        "https://codeload.github.com/"
        f"{repo}/zip/refs/heads/{urllib.parse.quote(branch)}"
    )
    body, _ = fetch(url)
    import io
    import zipfile

    archive = zipfile.ZipFile(io.BytesIO(body))
    names = erb_names([n for n in archive.namelist() if n.lower().endswith(".erb")])
    if not names:
        return None
    counts = new_counts()
    for name in pick(names):
        try:
            count_text(decode(archive.read(name)[:MAX_BYTES]), counts)
        except Exception:
            continue
    return counts


# -------------------------------- wiki --------------------------------

BOX = re.compile(r'<div class=[\'"]?era-game-box[\'"]?>(.*?)(?=<div class=[\'"]?era-game-box|</main>)', re.S)


def wiki_entries():
    out = []
    for series in SERIES:
        html, _ = fetch(f"https://erag.eu.org/{series}/")
        text = html.decode("utf-8", "ignore")
        for index, box in enumerate(BOX.findall(text)):
            name = re.search(r"<b>([^<]+)</b>", box)
            file_name = re.search(r"<code>([^<]+)\.zip</code>", box, re.I)
            url = re.search(r'window\.open\("([^"]+)"', box)
            if not url:
                continue
            name = (name.group(1).strip() if name else "")
            file_name = (file_name.group(1).strip() if file_name else None)
            ident = slug(re.sub(r"\.zip$", "", file_name, flags=re.I)) if file_name else slug(name)
            out.append({
                "id": ident or f"{series}-{index}",
                "series": series,
                "name": name,
                "url": url.group(1),
            })
    return out


def main():
    print("wiki …")
    wiki = wiki_entries()
    print(f"  {len(wiki)} 条")

    print("gitgud …")
    projects = list(gitgud_groups())
    seen, gitgud = set(), []
    for project in projects:
        path = project.get("path_with_namespace", "")
        name = project.get("name", "")
        branch = project.get("default_branch", "")
        ident = "gg-" + slug(path.rsplit("/", 1)[-1] or name)
        if not path or not branch or ident in seen:
            continue
        if "/meta/" in path or path.startswith("era-games-zh/meta"):
            continue
        seen.add(ident)
        gitgud.append({"id": ident, "project": project["id"], "branch": branch,
                       "name": name})
    print(f"  {len(gitgud)} 条")

    print("github …")
    verified = []
    for repo, branch in GITHUB_GAMES:
        verified.append({"id": "gh-" + slug(repo.rsplit("/", 1)[-1]), "repo": repo,
                         "branch": branch})
        print(f"  {repo}@{branch}")

    jobs = [(item["id"], "wiki", item) for item in wiki]
    jobs += [(item["id"], "gitgud", item) for item in gitgud]
    jobs += [(item["id"], "github", item) for item in verified]

    result = {}

    def run(job):
        ident, kind, item = job
        print(f"  … {ident}", file=sys.stderr, flush=True)
        try:
            if kind == "wiki":
                counts = probe_zip(item["url"])
            elif kind == "gitgud":
                counts = probe_gitgud(item["project"], item["branch"])
            else:
                counts = probe_github(item["repo"], item["branch"])
        except Exception as exc:
            print(f"  {ident} 探测失败：{exc}", file=sys.stderr)
            return ident, None
        return ident, counts

    # 10 路并发会把公益 CDN 打出限速，静默丢一半条目；慢一点但拿得全。
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        for ident, counts in pool.map(run, jobs):
            if counts and sum(counts.values()) >= 30:
                result[ident] = counts

    # 画蛇添足三个变体共用同一份代码，标签也必须一致。
    snake = probe_gitgud(SNAKE_PROJECT, "main")
    if snake:
        for variant in ("eratw-snake-full", "eratw-snake-lite", "eratw-snake-code"):
            result[variant] = dict(snake)

    payload = {
        "generatedAt": datetime.datetime.utcnow().strftime("%Y-%m-%dT%H:%M:%SZ"),
        "entries": result,
    }
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, ensure_ascii=False, indent=1, sort_keys=True)

    print(f"\n有计数 {len(result)} / 计划 {len(jobs) + 3}")
    for ident, counts in sorted(result.items()):
        print(f"  {ident:34s} zh={counts['zh']:5d} ja={counts['ja']:5d} "
              f"en={counts['en']:5d} ko={counts['ko']:5d}")


if __name__ == "__main__":
    main()
