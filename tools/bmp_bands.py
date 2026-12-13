"""BMP 像素工具：从窗口截图里找出「有文字的行带」，用来点 era 标题页的文字按钮。

era 标题页是黑底彩字，按钮就是若干行文字。按行统计非背景像素即可把它们切出来，
比盲扫坐标稳得多，也不依赖各游戏的排版。
"""
import struct


def load_bmp(path):
    data = open(path, "rb").read()
    off = struct.unpack("<I", data[10:14])[0]
    w, h = struct.unpack("<ii", data[18:26])
    bpp = struct.unpack("<H", data[28:30])[0]
    top_down = h < 0
    h = abs(h)
    stride = ((w * bpp // 8 + 3) // 4) * 4
    return {"w": w, "h": h, "bpp": bpp, "off": off, "stride": stride,
            "top_down": top_down, "data": data}


def pixel(img, x, y):
    bpp = img["bpp"] // 8
    row = y if img["top_down"] else img["h"] - 1 - y
    p = img["off"] + row * img["stride"] + x * bpp
    b, g, r = img["data"][p], img["data"][p + 1], img["data"][p + 2]
    return r, g, b


def dominant_color(img, step=6):
    from collections import Counter
    c = Counter()
    for y in range(0, img["h"], step):
        for x in range(0, img["w"], step):
            c[pixel(img, x, y)] += 1
    return c.most_common(1)[0][0]


def text_bands(path, min_rows=1, bg_tol=60, min_count=4):
    """返回 [(cy, cx, band_h, band_w)]，坐标是相对图片宽高的比例（0-1）。"""
    img = load_bmp(path)
    w, h = img["w"], img["h"]
    if w < 50 or h < 50:
        return []
    bg = dominant_color(img)
    step = max(1, w // 400)
    counts = []
    extents = []
    for y in range(h):
        n, lo, hi = 0, w, 0
        for x in range(0, w, step):
            r, g, b = pixel(img, x, y)
            if abs(r - bg[0]) + abs(g - bg[1]) + abs(b - bg[2]) > bg_tol:
                n += 1
                lo = min(lo, x)
                hi = max(hi, x)
        counts.append(n)
        extents.append((lo, hi))
    bands = []
    y = 0
    while y < h:
        if counts[y] >= min_count:
            y0 = y
            lo, hi = extents[y]
            while y < h and counts[y] >= min_count:
                lo = min(lo, extents[y][0])
                hi = max(hi, extents[y][1])
                y += 1
            bh = y - y0
            if bh >= 8 and bh <= 46 and (hi - lo) > 30:
                bands.append((y0 + bh / 2, (lo + hi) / 2, bh, hi - lo))
        else:
            y += 1
    return [(cy / h, cx / w, bh, bw) for cy, cx, bh, bw in bands]
