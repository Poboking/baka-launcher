# 性能读数：跑一组 ignored 基准，把 eprintln 的读数原样抄出来。
#
# 预算见 DESIGN.md §13。**读数一律以 release 为准**；`-Debug` 只用来快速对比。
# 真实语料路径按本机实际传，缺省时跳过需要语料的基准（不伪造读数）。
#
# 用法：
#   pwsh tools/perf.ps1
#   pwsh tools/perf.ps1 -Game 'D:\Game\eratw\eratw-sub-modding-eratw4.980-260326-SANYOUSEI(PC)'
#   pwsh tools/perf.ps1 -Debug -Filter perf_overlay
param(
  [string]$Game = $env:BAKA_SMOKE_GAME,
  [string]$Filter = 'perf_',
  [switch]$Debug
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

# 外网走 Clash；与分析无关，但 cargo 首次拉依赖时需要。
$env:HTTP_PROXY = 'http://127.0.0.1:7890'
$env:HTTPS_PROXY = 'http://127.0.0.1:7890'
$env:ALL_PROXY = 'http://127.0.0.1:7890'
$env:NO_PROXY = 'localhost,127.0.0.1,::1'

if ($Game) {
  $env:BAKA_SMOKE_GAME = $Game
  Write-Host "语料：$Game"
} else {
  Remove-Item Env:BAKA_SMOKE_GAME -ErrorAction SilentlyContinue
  Write-Host '语料：未指定（跳过需要真实语料的基准）'
}

$profile = if ($Debug) { @() } else { @('--release') }
$rev = (git -C $root rev-parse --short HEAD)
$stamp = Get-Date -Format 'yyyy-MM-dd HH:mm'
Write-Host "commit=$rev profile=$(if ($Debug) { 'debug' } else { 'release' }) at $stamp"
Write-Host ''

$args = @('test', '--manifest-path', "$root/src-tauri/Cargo.toml", '--lib') + $profile +
  @($Filter, '--', '--ignored', '--nocapture', '--test-threads=1')

& cargo @args 2>&1 | ForEach-Object {
  # 只留读数行与失败行，中间那堆编译/测试框架噪音不往屏幕上倒。
  if ($_ -match '耗时|linked=|清单：|冷校验|热校验|test result|FAILED|panicked') { $_ }
}

Write-Host ''
Write-Host '判据：热校验 ≤1.5 s（release）。冷校验受 Defender 与 16k 文件打开成本约束，不作门闸。'
