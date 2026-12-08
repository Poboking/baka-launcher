param([string]$Exe = 'D:\DSH\BaKa启动器\src-tauri\target\release\baka-launcher.exe', [int]$Runs = 5)

$samples = @()
for ($i = 1; $i -le $Runs; $i++) {
  Get-Process -Name 'baka-launcher' -ErrorAction SilentlyContinue | Stop-Process -Force
  Start-Sleep -Milliseconds 800
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $p = Start-Process -FilePath $Exe -PassThru
  $seen = $false
  while ($sw.ElapsedMilliseconds -lt 15000) {
    if ($p.HasExited) { break }
    $p.Refresh()
    if ($p.MainWindowHandle -ne 0) { $seen = $true; break }
    Start-Sleep -Milliseconds 5
  }
  $sw.Stop()
  if (-not $seen) { Write-Output ("run {0}: window never appeared" -f $i); continue }
  $samples += $sw.ElapsedMilliseconds
  Write-Output ("run {0}: {1} ms" -f $i, $sw.ElapsedMilliseconds)
}
if ($samples.Count -gt 0) {
  $sorted = $samples | Sort-Object
  $med = $sorted[[int][math]::Floor($sorted.Count / 2)]
  Write-Output ("min={0} ms  median={1} ms  max={2} ms" -f $sorted[0], $med, $sorted[-1])
}
Get-Process -Name 'baka-launcher' -ErrorAction SilentlyContinue | Stop-Process -Force
