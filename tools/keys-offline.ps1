# 把密钥加密归档搬到离线介质，并当场校验。
#
# 只拷「归档 + 校验文件 + 说明」；密码文件永远不跟着走——归档与密码在同一块介质上，
# 等于没加密。目标盘与密码文件位于同一块物理盘时直接拒：同一块盘的两个分区不是备份。
#
# 用法（插上 U 盘/移动硬盘后）：
#   pwsh -File tools\keys-offline.ps1 -Target E:\
#
# 退出码：0 = 已拷贝且哈希一致；非 0 = 拒绝或校验失败。

param(
    [Parameter(Mandatory = $true)][string]$Target,
    [string]$BackupDir = 'D:\DSH\BaKa启动器-keys-backup',
    [string]$PasswordFile = 'D:\DSH\BaKa启动器-keys\BACKUP-PASSWORD.txt'
)

$ErrorActionPreference = 'Stop'

function Fail([string]$message) {
    Write-Host "拒绝：$message"
    exit 1
}

if (-not (Test-Path -LiteralPath $BackupDir)) { Fail "备份目录不存在：$BackupDir" }
if (-not (Test-Path -LiteralPath $PasswordFile)) { Fail "找不到密码文件：$PasswordFile（不知道该保护什么就不搬）" }

$archive = Get-ChildItem -LiteralPath $BackupDir -Filter 'baka-launcher-keys-*.7z' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $archive) { Fail "备份目录里没有 .7z 归档" }

$sums = Join-Path $BackupDir 'SHA256SUMS.txt'
if (-not (Test-Path -LiteralPath $sums)) { Fail "没有 SHA256SUMS.txt，无法校验复制结果" }

$targetRoot = [System.IO.Path]::GetPathRoot($Target)
$passwordRoot = [System.IO.Path]::GetPathRoot($PasswordFile)
if ($targetRoot -eq $passwordRoot) {
    Fail "目标是密码文件所在的卷（$passwordRoot）。归档与密码不能同盘。"
}

# 同卷比较挡不住"同一块物理盘的两个分区"，能查到物理盘号时再比一次。
try {
    $passwordDisk = (Get-Partition -DriveLetter $passwordRoot.TrimEnd(':\')).DiskNumber
    $targetDisk = (Get-Partition -DriveLetter $targetRoot.TrimEnd(':\')).DiskNumber
    if ($passwordDisk -eq $targetDisk) {
        Fail "目标和密码文件在同一块物理盘（disk $targetDisk）。换一块可移动介质。"
    }
} catch {
    # 查不到分区信息（权限/动态盘）就只按卷判断，不因为查不到就悄悄放过也不因此拒绝。
}

$dest = Join-Path $Target 'baka-launcher-keys'
New-Item -ItemType Directory -Force -Path $dest | Out-Null

$files = @($archive.FullName, $sums,
    (Join-Path $BackupDir 'BACKUP-MANIFEST.json'),
    (Join-Path $BackupDir 'BACKUP-README.md')) | Where-Object { Test-Path -LiteralPath $_ }

foreach ($file in $files) {
    Copy-Item -LiteralPath $file -Destination $dest -Force
}

# 校验：拿 SHA256SUMS.txt 里那一行比**拷过去的那份**，不是比源文件。
$line = (Get-Content -LiteralPath $sums | Where-Object { $_ -match [regex]::Escape($archive.Name) } |
    Select-Object -First 1)
if (-not $line) { Fail "SHA256SUMS.txt 里没有 $($archive.Name) 的记录" }
$expected = ($line -split '\s+')[0].ToLowerInvariant()
$copied = Join-Path $dest $archive.Name
$actual = (Get-FileHash -LiteralPath $copied -Algorithm SHA256).Hash.ToLowerInvariant()

if ($actual -ne $expected) {
    Fail "复制后哈希不一致：期望 $expected，实得 $actual"
}
if (Get-ChildItem -LiteralPath $dest -Filter '*PASSWORD*') {
    Fail "目标目录里出现密码文件——立刻删掉它，归档与密码必须分开"
}

Write-Host "已拷贝：$copied"
Write-Host "SHA256 一致：$actual"
Write-Host "密码文件仍在 $passwordRoot，不在这块介质上。"
exit 0
