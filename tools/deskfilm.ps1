# 抓一组桌面帧：最小化动画由宿主（Rust）直接画在分层窗口上，CDP 页面截图看不到，
# 只能从屏幕抄。抄完把每帧相对开拍的时刻一起打出来，好判断哪几帧落在动画里。
#
#   pwsh -File tools/deskfilm.ps1 -Dir .baka-debug/native-film -Frames 8
#   pwsh -File tools/deskfilm.ps1 -Crop 0,-760,0,0 -Frames 20 -Interval 5   # 只抄底部一条
#
# 一帧的真实成本是 BitBlt 整屏 + CAPTUREBLT（必须带，否则抄不到分层窗口），
# 2576×1456 上约 100–150 ms —— 所以默认间隔给 100，想看清某一段就裁小区域。
# 三件事让代价不白花：DIB 常驻（不碰 GDI+）、缩放与编码自己写 BMP、
# 点击在后台进程里起（不等 node 启动那 200 ms）。
param(
  [string]$Dir = '.baka-debug/native-film',
  [int]$Frames = 8,
  [int]$Interval = 100,
  [int]$Press = 120,
  # 开拍后多久按下去（ms）：给抓屏预热留出空转的余量。
  [int]$Delay = 300,
  [string]$Selector = '.win-btn',
  [int]$Index = 1,
  # 相对窗口矩形的裁剪：左、上、右、下（负数从右边/下边算）。全 0 = 整窗。
  [int]$Left = 0,
  [int]$Top = 0,
  [int]$Right = 0,
  [int]$Bottom = 0,
  # 落盘前先缩几倍：读图时够看形状，PNG 也不会大到读不动。
  [int]$Scale = 2,
  [switch]$NoClick
)

Set-Location (Split-Path -Parent $PSScriptRoot)

Add-Type @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

public class DeskFilm {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
  [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr h, IntPtr dc);
  [DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleDC(IntPtr dc);
  [DllImport("gdi32.dll")] public static extern bool DeleteDC(IntPtr dc);
  [DllImport("gdi32.dll")] public static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
  [DllImport("gdi32.dll")] public static extern bool DeleteObject(IntPtr obj);
  [DllImport("gdi32.dll")] public static extern bool BitBlt(IntPtr d, int dx, int dy, int w, int h, IntPtr s, int sx, int sy, int rop);
  [StructLayout(LayoutKind.Sequential)] public struct BITMAPINFOHEADER {
    public int biSize; public int biWidth; public int biHeight; public short biPlanes;
    public short biBitCount; public int biCompression; public int biSizeImage;
    public int biXPelsPerMeter; public int biYPelsPerMeter; public int biClrUsed; public int biClrImportant;
  }
  [StructLayout(LayoutKind.Sequential)] public struct BITMAPINFO {
    public BITMAPINFOHEADER bmiHeader; public int bmiColors;
  }
  [DllImport("gdi32.dll")] public static extern IntPtr CreateDIBSection(IntPtr dc, ref BITMAPINFO info, int usage, out IntPtr bits, IntPtr section, int offset);

  const int SRCCOPY = 0x00CC0020;
  const int CAPTUREBLT = 0x40000000;

  public static IntPtr Find() {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      var sb = new StringBuilder(256); GetClassName(h, sb, 256);
      if (sb.ToString() == "Tauri Window") { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static RECT RectOf(IntPtr h) { RECT r; GetWindowRect(h, out r); return r; }

  /// 一块常驻的抓屏靶子：BitBlt 进 DIB，再自己缩、自己写 BMP。
  public class Grabber : IDisposable {
    readonly IntPtr screen, mem, dib, previous, bits;
    readonly int w, h;
    readonly byte[] full;

    public Grabber(int width, int height) {
      w = width; h = height;
      screen = GetDC(IntPtr.Zero);
      mem = CreateCompatibleDC(screen);
      var info = new BITMAPINFO();
      info.bmiHeader.biSize = Marshal.SizeOf(typeof(BITMAPINFOHEADER));
      info.bmiHeader.biWidth = w;
      info.bmiHeader.biHeight = -h;          // 负高度 = 自上而下，和写 BMP 时的翻转方向对得上
      info.bmiHeader.biPlanes = 1;
      info.bmiHeader.biBitCount = 32;
      info.bmiHeader.biCompression = 0;      // BI_RGB
      dib = CreateDIBSection(mem, ref info, 0, out bits, IntPtr.Zero, 0);
      previous = SelectObject(mem, dib);
      full = new byte[w * h * 4];
    }

    public void Shot(int x, int y) {
      BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY | CAPTUREBLT);
      Marshal.Copy(bits, full, 0, full.Length);
    }

    /// `scale` 倍块平均后写 24 位 BMP（BMP 是自下而上，所以要倒着写行）。
    public void Save(string path, int scale) {
      scale = Math.Max(1, scale);
      int sw = w / scale, sh = h / scale;
      int rowBytes = sw * 3;
      int pad = (4 - rowBytes % 4) % 4;
      int stride = rowBytes + pad;
      int size = 54 + stride * sh;
      var buf = new byte[size];
      buf[0] = (byte)'B'; buf[1] = (byte)'M';
      PutInt(buf, 2, size); PutInt(buf, 10, 54); PutInt(buf, 14, 40);
      PutInt(buf, 18, sw); PutInt(buf, 22, sh);
      buf[26] = 1; buf[28] = 24;
      PutInt(buf, 34, stride * sh);

      int pos = 54;
      int n = 0;
      for (int y = sh - 1; y >= 0; y--) {
        for (int x = 0; x < sw; x++) {
          int b = 0, g = 0, r = 0;
          for (int dy = 0; dy < scale; dy++) {
            int sy = y * scale + dy;
            if (sy >= h) continue;
            int row = sy * w * 4;
            for (int dx = 0; dx < scale; dx++) {
              int sx = x * scale + dx;
              if (sx >= w) continue;
              int p = row + sx * 4;
              b += full[p]; g += full[p + 1]; r += full[p + 2]; n++;
            }
          }
          if (n == 0) n = 1;
          buf[pos++] = (byte)(b / n);
          buf[pos++] = (byte)(g / n);
          buf[pos++] = (byte)(r / n);
          n = 0;
        }
        pos += pad;
      }
      File.WriteAllBytes(path, buf);
    }

    static void PutInt(byte[] buf, int at, int value) {
      buf[at] = (byte)(value & 0xFF);
      buf[at + 1] = (byte)((value >> 8) & 0xFF);
      buf[at + 2] = (byte)((value >> 16) & 0xFF);
      buf[at + 3] = (byte)((value >> 24) & 0xFF);
    }

    public void Dispose() {
      SelectObject(mem, previous);
      DeleteObject(dib);
      DeleteDC(mem);
      ReleaseDC(IntPtr.Zero, screen);
    }
  }
}
'@

$hwnd = [DeskFilm]::Find()
if ($hwnd -eq [IntPtr]::Zero) { throw '找不到主窗口（Tauri Window）' }
$rect = [DeskFilm]::RectOf($hwnd)
$w = $rect.Right - $rect.Left
$h = $rect.Bottom - $rect.Top
"窗口 ($($rect.Left),$($rect.Top)) ${w}×${h}"

$cropX = $rect.Left + $Left
$cropY = $rect.Top + $Top
$cropW = if ($Right -le 0) { $w - $Left + $Right } else { $Right - $Left }
$cropH = if ($Bottom -le 0) { $h - $Top + $Bottom } else { $Bottom - $Top }
if ($cropW -le 0 -or $cropH -le 0) { throw "裁剪区为空：${cropW}×${cropH}" }
"抄 ($cropX,$cropY) ${cropW}×${cropH} 缩放 1/$Scale"

New-Item -ItemType Directory -Force -Path $Dir | Out-Null
Get-ChildItem $Dir -Filter '*.png' -ErrorAction SilentlyContinue | Remove-Item -Force
Get-ChildItem $Dir -Filter '*.bmp' -ErrorAction SilentlyContinue | Remove-Item -Force

# 开拍前先空抄两帧：首帧要打通 GDI 与 DWM 通路，那一帧能慢到 200 ms，
# 落进动画里就是"第一帧永远停在起点"的假象。
$grabber = New-Object DeskFilm+Grabber $cropW, $cropH
for ($i = 0; $i -lt 2; $i++) { $grabber.Shot($cropX, $cropY) }

if (-not $NoClick) {
  # 两个动作都**排进页面自己的定时器**：node 启动要几百毫秒，等它返回再开拍，
  # 动画早跑掉一半了。排好队之后 eval 立刻返回，开拍时刻和点击时刻都已知。
  $js = "(()=>{const b=document.querySelectorAll('$Selector')[$Index];" +
        "setTimeout(()=>b.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true})),$Delay);" +
        "setTimeout(()=>b.click(),$($Delay + $Press));})()"
  node tools/debug.mjs eval $js | Out-Null
}

$clock = [System.Diagnostics.Stopwatch]::StartNew()
$stamps = New-Object System.Collections.ArrayList
for ($i = 0; $i -lt $Frames; $i++) {
  $grabber.Shot($cropX, $cropY)
  $grabber.Save((Join-Path $Dir ('f-{0:d2}.bmp' -f $i)), $Scale)
  [void]$stamps.Add($clock.Elapsed.TotalMilliseconds)
  if ($i -lt $Frames - 1) { Start-Sleep -Milliseconds $Interval }
}
$grabber.Dispose()
$clickAt = $Delay + $Press

Add-Type -AssemblyName System.Drawing
$prev = 0.0
for ($i = 0; $i -lt $stamps.Count; $i++) {
  $bmp = Join-Path $Dir ('f-{0:d2}.bmp' -f $i)
  $png = Join-Path $Dir ('f-{0:d2}.png' -f $i)
  $img = [System.Drawing.Bitmap]::FromFile($bmp)
  $img.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
  $img.Dispose()
  # 第三列是"动画时间"：0 = 点击那一刻，负数是还没点。
  "f-{0:d2}  +{1:d4} ms（间隔 {2:d3}，动画 {3:d4}）" -f $i, [int]$stamps[$i], [int]($stamps[$i] - $prev), [int]($stamps[$i] - $clickAt)
  $prev = $stamps[$i]
}
"存了 $($stamps.Count) 帧到 $Dir（点击排在开拍后 ${clickAt} ms）"
