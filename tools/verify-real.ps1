# 跑两条默认 ignored 的真机测试：真实 0.1.1 安装包验签、真实签名资源包安装与篡改拒绝。
#
# 为什么不塞进默认套件：这两条要真实发布包、真实清单与真实签名资源包，
# 默认套件零网络零语料（AGENTS §4.4）。但路径不该靠猜——本脚本把本机夹具
# 目录写死成默认值，换机时用环境变量或参数覆盖。
#
# 夹具目录在仓库外（D:\DSH\BakaRealAssets，约 5.9 MB）：真实 0.1.1 安装包、
# 对应 latest.json、已签名资源包、打包记录（公钥从里面取）。它不属于任何
# worktree，所以 worktree 全清掉也不会打死本脚本。
#
# 用法：
#   pwsh -File tools/verify-real.ps1
#   pwsh -File tools/verify-real.ps1 -ReleaseAsset D:\x\setup.exe -LatestJson D:\x\latest.json `
#        -PackZip D:\x\web-assets.zip -PackPubkey <64 hex>
#
# 退出码：两条都过 0；任一缺失前置或失败非 0（并指出缺哪个文件/变量）。

[CmdletBinding()]
param(
    [string]$ReleaseAsset = $env:BAKA_REAL_UPDATE_ASSET,
    [string]$LatestJson = $env:BAKA_REAL_LATEST_JSON,
    [string]$PackZip = $env:BAKA_PACK_ZIP,
    [string]$PackPubkey = $env:BAKA_PACK_PUBKEY,
    [string]$FixturesRoot = 'D:\DSH\BakaRealAssets'
)

$ErrorActionPreference = 'Stop'

# 统一 PATH：裸 pwsh 下 cmd.exe / cargo / node 不在 PATH 时脚本会假失败。
$env:PATH = "C:\Windows\System32;D:\DSH\git\cmd;D:\Code\Nodejs;D:\Code\Nodejs\node_global;C:\Users\123\.cargo\bin;" + $env:PATH

$repo = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $repo 'src-tauri\Cargo.toml'

function Resolve-Input([string]$Value, [string]$Default, [string]$What) {
    if ([string]::IsNullOrWhiteSpace($Value)) { $Value = $Default }
    if (-not (Test-Path -LiteralPath $Value)) {
        throw "$What 不存在：$Value`n用参数或环境变量指定真实位置后重试。"
    }
    return (Resolve-Path -LiteralPath $Value).Path
}

$releaseAsset = Resolve-Input $ReleaseAsset (Join-Path $FixturesRoot 'Baka.Launcher_0.1.1_x64-setup.exe') '真实 0.1.1 安装包（BAKA_REAL_UPDATE_ASSET）'
$latestJson = Resolve-Input $LatestJson (Join-Path $FixturesRoot '04-latest-v0.1.1.json') '对应的 latest.json（BAKA_REAL_LATEST_JSON）'
$packZip = Resolve-Input $PackZip (Join-Path $FixturesRoot 'web-assets-0.1.6.zip') '已签名资源包（BAKA_PACK_ZIP）'

if ([string]::IsNullOrWhiteSpace($PackPubkey)) {
    # 公钥与资源包是同一把测试钥：演练记录里留了明文，缺了就指到那份记录。
    # 注意：那份记录里还有 treeHash 也是 64 位 hex，只认「签名公钥」那一行。
    $runLog = Join-Path $FixturesRoot '08-pack-assets-run.txt'
    if (Test-Path -LiteralPath $runLog) {
        $match = Select-String -LiteralPath $runLog -Pattern '签名公钥\s*[:：]\s*([0-9a-fA-F]{64})' | Select-Object -First 1
        if ($match) { $PackPubkey = $match.Matches[0].Groups[1].Value.ToLowerInvariant() }
    }
}
if ([string]::IsNullOrWhiteSpace($PackPubkey)) {
    throw '缺少 BAKA_PACK_PUBKEY（与打包 --key 种子对应的 64 位 hex 公钥）。'
}

$env:BAKA_REAL_UPDATE_ASSET = $releaseAsset
$env:BAKA_REAL_LATEST_JSON = $latestJson
$env:BAKA_PACK_ZIP = $packZip
$env:BAKA_PACK_PUBKEY = $PackPubkey

Write-Host "安装包    $releaseAsset"
Write-Host "清单      $latestJson"
Write-Host "资源包    $packZip"
Write-Host "公钥      $PackPubkey"
Write-Host ''

$failures = @()

function Invoke-Real([string]$Name, [string]$Filter) {
    Write-Host "=== $Name ==="
    & cargo test --manifest-path $manifest --lib $Filter -- --ignored --nocapture
    if ($LASTEXITCODE -ne 0) {
        $script:failures += $Name
        Write-Host "FAILED: $Name (exit $LASTEXITCODE)"
    }
    Write-Host ''
}

Invoke-Real '真实安装包验签' 'verify_real_release'
Invoke-Real '真实资源包安装与篡改拒绝' 'real_packaged_zip_installs_and_tamper_is_rejected'

if ($failures.Count -gt 0) {
    Write-Host ("失败：" + ($failures -join '、'))
    exit 1
}
Write-Host '两条真机测试均通过。'
exit 0