"""清单全量冒烟 v2。

每条：下载 → 解包 → 找游戏根 → 启动 → 等窗口 → 点「开始」候选位 → 观察是否换页/报错 → 清理。

判定信号全部可机读：主窗口存在 + 客户区有内容、错误框（#32770 及 WindowsForms 报错框）、
emuera.log 尾部内容、点击后画面像素差分。带 exe 崩溃时自动注入现代 Emuera 重试，
用来区分「包本身坏」和「包里的老 exe 跑不动」。
"""
import ctypes
import ctypes.wintypes as wt
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import time
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from bmp_bands import text_bands  # noqa: E402

CATALOG = r"D:\BakaLauncher\catalog\zh.json"
WORK = r"D:\DSH\BaKa启动器\.baka-debug\smoke"
DL = os.path.join(WORK, "dl")
GAME = os.path.join(WORK, "game")
REPORT = os.environ.get("SMOKE_REPORT") or os.path.join(WORK, "report.jsonl")
RUNTIME = os.path.join(WORK, "runtime")
PROXY = "http://127.0.0.1:7890"
CURL = r"C:\Windows\System32\curl.exe"
SKIP_BYTES = 240 << 20

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
WNDENUMPROC = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
ERROR_WORDS = ("エラー", "error", "Error", "错误", "例外", "警告", "スクリプト")


def windows_of(pid):
    found = []
    def cb(hwnd, _):
        p = wt.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(p))
        if p.value == pid:
            found.append(hwnd)
        return True
    user32.EnumWindows(WNDENUMPROC(cb), 0)
    return found


def win_info(hwnd):
    title = ctypes.create_unicode_buffer(512)
    cls = ctypes.create_unicode_buffer(256)
    user32.GetWindowTextW(hwnd, title, 512)
    user32.GetClassNameW(hwnd, cls, 256)
    rect = wt.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rect))
    return {"hwnd": hwnd, "title": title.value, "class": cls.value,
            "visible": bool(user32.IsWindowVisible(hwnd)),
            "w": rect.right - rect.left, "h": rect.bottom - rect.top,
            "x": rect.left, "y": rect.top}


def child_texts(hwnd):
    out = []
    def cb(child, _):
        buf = ctypes.create_unicode_buffer(1024)
        user32.GetWindowTextW(child, buf, 1024)
        if buf.value.strip():
            out.append(buf.value.strip())
        return True
    user32.EnumChildWindows(hwnd, WNDENUMPROC(cb), 0)
    return out[:10]


def focus(hwnd):
    """把目标窗口提到最前：GPU 绘制的窗口只有真在最前时屏幕像素才有效。"""
    HWND_TOPMOST = -1
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW = 0x0002, 0x0001, 0x0040
    user32.SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW)
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.35)


def sample_colors(hwnd, info, nx=16, ny=10):
    """按屏幕坐标采样（GetWindowDC 对 GPU 窗口不可靠）。"""
    hdc = user32.GetDC(0)
    if not hdc:
        return []
    try:
        cols = []
        for j in range(ny):
            for i in range(nx):
                x = info["x"] + int(info["w"] * (i + 0.5) / nx)
                y = info["y"] + int(info["h"] * (j + 0.5) / ny)
                cols.append(gdi32.GetPixel(hdc, x, y) & 0xFFFFFF)
        return cols
    finally:
        user32.ReleaseDC(0, hdc)


def grab_screen(info, path):
    hdc_screen = user32.GetDC(0)
    hdc_mem = gdi32.CreateCompatibleDC(hdc_screen)
    bmp = gdi32.CreateCompatibleBitmap(hdc_screen, info["w"], info["h"])
    gdi32.SelectObject(hdc_mem, bmp)
    gdi32.BitBlt(hdc_mem, 0, 0, info["w"], info["h"], hdc_screen, info["x"], info["y"], 0x00CC0020)
    bmi = ctypes.create_string_buffer(struct.pack(
        "<IiiHHIIiiII", 40, info["w"], info["h"], 1, 24, 0, 0, 0, 0, 0, 0), 40)
    stride = ((info["w"] * 3 + 3) // 4) * 4
    px = ctypes.create_string_buffer(stride * info["h"])
    gdi32.GetDIBits(hdc_mem, bmp, 0, info["h"], px, bmi, 0)
    with open(path, "wb") as f:
        f.write(struct.pack("<2sIHHI", b"BM", 54 + len(px), 0, 0, 54) + bmi.raw + px.raw)
    gdi32.DeleteObject(bmp)
    gdi32.DeleteDC(hdc_mem)
    user32.ReleaseDC(0, hdc_screen)


def grab_bmp(hwnd, info, path, tag="x"):
    """PrintWindow 抓成 24 位 BMP（不做 PNG 转换，交给外层按需转）。"""
    hdc_win = user32.GetWindowDC(hwnd)
    hdc_mem = gdi32.CreateCompatibleDC(hdc_win)
    bmp = gdi32.CreateCompatibleBitmap(hdc_win, info["w"], info["h"])
    gdi32.SelectObject(hdc_mem, bmp)
    ok = user32.PrintWindow(hwnd, hdc_mem, 2)
    stride = ((info["w"] * 3 + 3) // 4) * 4
    bmi = struct.pack("<IiiHHIIiiII", 40, info["w"], -info["h"], 1, 24, 0, 0, 0, 0, 0, 0)
    bmi_buf = ctypes.create_string_buffer(bmi, 40)
    pixels = ctypes.create_string_buffer(stride * info["h"])
    gdi32.GetDIBits(hdc_mem, bmp, 0, info["h"], pixels, bmi_buf, 0)
    header = struct.pack("<2sIHHI", b"BM", 54 + len(pixels), 0, 0, 54) + bmi
    with open(path, "wb") as f:
        f.write(header)
        f.write(pixels.raw)
    gdi32.DeleteObject(bmp)
    gdi32.DeleteDC(hdc_mem)
    user32.ReleaseDC(hwnd, hdc_win)
    return bool(ok)


def find_render(main):
    best = None
    for k in [k for k in _kids(main)]:
        i = win_info(k)
        if "Window.8" in i["class"] and i["w"] > 200 and i["h"] > 200:
            if best is None or i["w"] * i["h"] > best[1]:
                best = (k, i["w"] * i["h"])
    return best[0] if best else main


def _kids(h):
    out = []
    user32.EnumChildWindows(h, WNDENUMPROC(lambda c, _: out.append(c) or True), 0)
    return out


def click_text_button(hwnd, fx, fy):
    i = win_info(hwnd)
    if os.environ.get("REAL_MOUSE"):
        user32.SetForegroundWindow(hwnd)
        user32.SetCursorPos(i["x"] + int(i["w"] * fx), i["y"] + int(i["h"] * fy))
        time.sleep(0.15)
        user32.mouse_event(0x0002, 0, 0, 0, 0)
        user32.mouse_event(0x0004, 0, 0, 0, 0)
        return
    lp = (int(i["h"] * fy) << 16) | int(i["w"] * fx)
    user32.PostMessageW(hwnd, 0x0200, 0, lp)
    user32.PostMessageW(hwnd, 0x0201, 1, lp)
    user32.PostMessageW(hwnd, 0x0202, 0, lp)


def post_key(hwnd, vk):
    user32.PostMessageW(hwnd, 0x0100, vk, 0)   # WM_KEYDOWN
    user32.PostMessageW(hwnd, 0x0102, vk, 0)   # WM_CHAR
    user32.PostMessageW(hwnd, 0x0101, vk, 0xC0000001)  # WM_KEYUP


def logs_of(root):
    out = []
    for cur, dirs, files in os.walk(root):
        if cur[len(root):].count(os.sep) > 1:
            dirs[:] = []
            continue
        for f in files:
            if f.lower().endswith(".log") and "emuera" in f.lower():
                p = os.path.join(cur, f)
            elif f.lower() in ("error.log", "debug.log"):
                p = os.path.join(cur, f)
            else:
                continue
            try:
                tail = open(p, "rb").read()[-1200:].decode("cp932", "replace")
            except Exception:  # noqa: BLE001
                tail = ""
            if tail.strip():
                out.append({"file": f, "tail": tail.strip()[-500:]})
    return out[:3]


def download(url, dest):
    p = subprocess.run([CURL, "-x", PROXY, "-sSL", "--retry", "2", "--max-filesize", str(SKIP_BYTES),
                        "-o", dest, "-w", "%{http_code}\t%{size_download}", url],
                       capture_output=True, text=True, timeout=900)
    code, size = (p.stdout.strip().split("\t") + ["", ""])[:2]
    if "Maximum file size" in (p.stderr or ""):
        if os.path.exists(dest):
            os.remove(dest)
        return None, "skip_large"
    if code != "200" or not os.path.exists(dest) or os.path.getsize(dest) < 2000:
        return None, f"http {code or '?'} size {size or 0} {p.stderr.strip()[:60]}"
    return os.path.getsize(dest), None


def safe_unzip(zip_path, into):
    last = None
    for meta in ("utf-8", "cp932"):
        try:
            with zipfile.ZipFile(zip_path, metadata_encoding=meta) as z:
                z.extractall(into)
            return None
        except Exception as exc:  # noqa: BLE001
            last = exc
            shutil.rmtree(into, ignore_errors=True)
            os.makedirs(into, exist_ok=True)
    return str(last)[:160]


def find_root(base):
    cands = []
    for cur, dirs, files in os.walk(base):
        depth = cur[len(base):].count(os.sep)
        if depth > 3:
            dirs[:] = []
            continue
        low = {d.lower() for d in dirs}
        erb_files = sum(1 for f in files if f.lower().endswith(".erb"))
        if "erb" in low or erb_files >= 5:
            cands.append((depth, -erb_files, cur))
    cands.sort()
    return cands[0][2] if cands else None


def find_exe(root):
    plain = None
    for cur, dirs, files in os.walk(root):
        if cur[len(root):].count(os.sep) > 1:
            dirs[:] = []
            continue
        for f in files:
            if f.lower().endswith(".exe"):
                path = os.path.join(cur, f)
                if "emuera" in f.lower():
                    return path
                plain = plain or path
    return plain


def inject(root):
    for name in os.listdir(RUNTIME):
        shutil.copy2(os.path.join(RUNTIME, name), os.path.join(root, name))
    return os.path.join(root, "Emuera.exe")


def kill(pid):
    subprocess.run(["taskkill", "/T", "/F", "/PID", str(pid)], capture_output=True, text=True)


def launch_and_watch(root, exe, tag, wait_s=18.0, settle_s=None):
    retry = bool(os.environ.get("RETRY"))
    settle_s = settle_s or (45.0 if retry else 30.0)
    res = {"exe": os.path.basename(exe), "tag": tag}
    try:
        proc = subprocess.Popen([exe], cwd=root, stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, creationflags=0x00000200)
    except Exception as exc:  # noqa: BLE001
        res.update(status="launch_fail", detail=str(exc)[:180])
        return res
    main = None
    deadline = time.time() + wait_s
    try:
        while time.time() < deadline:
            infos = [win_info(h) for h in windows_of(proc.pid)]
            vis = [w for w in infos if w["visible"] and w["w"] > 200 and w["h"] > 120]
            dialogs = [w for w in vis if w["class"] == "#32770"]
            if dialogs:
                texts = child_texts(dialogs[0]["hwnd"])
                res.update(status="error_dialog", dialog_title=dialogs[0]["title"], dialog=texts)
                return res
            cands = [w for w in vis if "NVOpenGLPbuffer" not in w["class"]
                     and "BroadcastEvent" not in w["class"] and w["w"] > 300 and w["h"] > 300]
            if cands:
                main = max(cands, key=lambda w: w["w"] * w["h"])
                break
            if proc.poll() is not None:
                break
            time.sleep(0.5)
        if main is None:
            res.update(status="exited" if proc.poll() is not None else "no_window",
                       exit=proc.poll(),
                       windows=[w["title"] for w in [win_info(h) for h in windows_of(proc.pid)]][:6])
            return res
        # 等加载完毕：画面抽样连续两次不变，才认为标题页出来了
        t_win = time.time()
        prev, stable = sample_colors(main["hwnd"], main), 0
        end = time.time() + settle_s
        while time.time() < end:
            time.sleep(2.0)
            now = sample_colors(main["hwnd"], main)
            stable = stable + 1 if sum(1 for a, b in zip(prev, now) if a != b) <= 1 else 0
            prev = now
            infos = [win_info(h) for h in windows_of(proc.pid)]
            dlg = [w for w in infos if w["class"] == "#32770" and w["visible"]]
            if dlg:
                res.update(status="error_dialog", dialog=child_texts(dlg[0]["hwnd"]))
                return res
            if stable >= 2 and len(set(prev)) >= 3:
                break
        res["load_s"] = round(time.time() - t_win, 1)
        colors = sample_colors(main["hwnd"], main)
        res.update(status="ok", title=main["title"], size=[main["w"], main["h"]],
                   colors=len(set(colors)))
        os.makedirs(os.path.join(WORK, "shots"), exist_ok=True)
        # GPU 绘制的窗口只有真在最前时屏幕像素才有效，所以提窗 + 屏幕抓图
        focus(main["hwnd"])
        shot_path = os.path.join(WORK, "shots", f"{tag}.bmp")
        grab_screen(main, shot_path)
        before = sample_colors(main["hwnd"], main)
        tried, started, hit = [], False, None
        rounds = 3 if retry else 1
        for rnd in range(rounds):
            # 每一轮都重新抓图重新找行带：慢游戏的标题页可能上一轮还在 loading
            grab_screen(main, shot_path)
            bands = text_bands(shot_path)
            max_bands = 10 if retry else 6
            cand = sorted(((cy, cx) for cy, cx, _bh, _bw in bands if 0.12 < cy < 0.985),
                          key=lambda t: -t[0])
            before = sample_colors(main["hwnd"], main)
            for cy, cx in cand[:max_bands]:
                click_text_button(main["hwnd"], cx, cy)
                tried.append(f"r{rnd}b{cx:.2f},{cy:.2f}")
                time.sleep(1.0)
                infos = [win_info(h) for h in windows_of(proc.pid)]
                dlg = [w for w in infos if w["class"] == "#32770" and w["visible"]]
                if dlg:
                    res.update(status="error_after_input", dialog=child_texts(dlg[0]["hwnd"]),
                               tried=tried)
                    return res
                now = sample_colors(main["hwnd"], main)
                if sum(1 for a, b in zip(before, now) if a != b) >= 3:
                    started, hit = True, tried[-1]
                    break
                before = now
            if started:
                break
            if retry:
                time.sleep(3.0)
        if not started and retry:
            ys = (0.58, 0.66, 0.74, 0.82, 0.90, 0.96)
            xs = (0.04, 0.18, 0.32, 0.46, 0.60, 0.74)
            for fy in ys:
                for fx in xs:
                    click_text_button(main["hwnd"], fx, fy)
                    tried.append(f"{fx:.2f},{fy:.2f}")
                    time.sleep(0.6)
                    now = sample_colors(main["hwnd"], main)
                    if sum(1 for a, b in zip(before, now) if a != b) >= 3:
                        started, hit = True, tried[-1]
                        break
                    before = now
                if started:
                    break
        # 再抓一张「开局后」的图，便于人工核对是否真进了游戏
        time.sleep(1.0)
        grab_screen(main, os.path.join(WORK, "shots", f"{tag}-after.bmp"))
        res["tried"] = tried
        res["hit"] = hit
        res["started"] = started
        res["log"] = logs_of(root)
        res["status"] = "ok" if started else "title_only"
        return res
    finally:
        kill(proc.pid)


def strip_single_wrapper(d):
    """去掉解包后唯一的顶层目录（GitHub/GitLab archive 都带这一层）。"""
    items = [i for i in os.listdir(d)]
    if len(items) == 1 and os.path.isdir(os.path.join(d, items[0])):
        return os.path.join(d, items[0])
    return d


def merge_tree(src, dst):
    for cur, _dirs, files in os.walk(src):
        rel = os.path.relpath(cur, src)
        target = dst if rel == "." else os.path.join(dst, rel)
        os.makedirs(target, exist_ok=True)
        for f in files:
            shutil.copy2(os.path.join(cur, f), os.path.join(target, f))


def run_one(e):
    t_start = time.time()
    rec = {"id": e["id"], "name": e["name"], "version": e.get("version"),
           "size": e.get("size")}
    shutil.rmtree(GAME, ignore_errors=True)
    os.makedirs(GAME, exist_ok=True)
    os.makedirs(DL, exist_ok=True)
    shutil.rmtree(WORK + "/shots_tmp", ignore_errors=True)
    jobs = []
    if e.get("downloadUrl"):
        jobs.append(e["downloadUrl"])
    jobs += [p["url"] for p in (e.get("parts") or [])]
    for idx, url in enumerate(jobs):
        dest = os.path.join(DL, f"{e['id']}-{idx}.zip")
        got, err = download(url, dest)
        if err == "skip_large":
            rec.update(status="skipped_large", detail=f"单包 > {SKIP_BYTES >> 20} MB，按约定不烧流量",
                       url=url[:120])
            return rec
        if err:
            rec.update(status="download_fail", detail=err, url=url[:120])
            return rec
        rec["bytes"] = rec.get("bytes", 0) + got
        stage = os.path.join(WORK, "stage", f"p{idx}")
        shutil.rmtree(stage, ignore_errors=True)
        os.makedirs(stage, exist_ok=True)
        err = safe_unzip(dest, stage)
        if err and not os.listdir(stage):
            rec.update(status="unzip_fail", detail=err)
            return rec
        os.remove(dest)
        # 按真实安装器语义落位：into=None 落到游戏根，into=X 落到 X 子目录
        into = None
        parts = e.get("parts") or []
        if parts:
            into = parts[idx - (1 if e.get("downloadUrl") else 0)].get("into")
        src = strip_single_wrapper(stage)
        if idx == 0 and not into:
            merge_tree(src, GAME)
        else:
            merge_tree(src, os.path.join(GAME, into) if into else os.path.join(GAME, f"p{idx}"))
    root = find_root(GAME)
    if not root:
        rec.update(status="no_erb")
        return rec
    exe = find_exe(root)
    if exe is None:
        exe = inject(root)
        rec["runtime"] = "injected"
    else:
        rec["runtime"] = "bundled"
    res = launch_and_watch(root, exe, e["id"])
    if res.get("status") in ("exited", "no_window") and rec["runtime"] == "bundled":
        # 老 exe 跑不动时换现代 Emuera 再试一次，区分「包坏」与「exe 老」
        exe2 = inject(root)
        res2 = launch_and_watch(root, exe2, e["id"] + "-rt")
        res2["retry_with_injected"] = True
        res2["first"] = {k: res.get(k) for k in ("status", "exit", "windows")}
        res = res2
        rec["runtime"] = "injected_after_bundled_fail"
    root_files = sorted(os.listdir(root))[:10]
    rec.update(res)
    rec["root_files"] = root_files
    rec["cost_s"] = round(time.time() - t_start, 1)
    return rec


def main():
    limit = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    only = sys.argv[2] if len(sys.argv) > 2 else None
    os.makedirs(WORK, exist_ok=True)
    cat = json.load(open(CATALOG, encoding="utf-8"))
    done = set()
    if os.path.exists(REPORT):
        for line in open(REPORT, encoding="utf-8"):
            try:
                done.add(json.loads(line)["id"])
            except Exception:  # noqa: BLE001
                pass
    n = 0
    with open(REPORT, "a", encoding="utf-8") as out:
        for e in cat["entries"]:
            if only and only not in e["id"]:
                continue
            if e["id"] in done:
                continue
            rec = run_one(e)
            out.write(json.dumps(rec, ensure_ascii=False) + "\n")
            out.flush()
            label = rec.get("status", "?")
            detail = str(rec.get("title") or rec.get("dialog") or rec.get("detail") or
                         rec.get("windows") or "")[:88]
            print(f"{label:18s} {rec['id']:30s} {rec.get('cost_s','?'):>5}s "
                  f"rt={rec.get('runtime','-'):8s} {detail}", flush=True)
            n += 1
            if limit and n >= limit:
                break


main()
