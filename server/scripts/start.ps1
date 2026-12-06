# Start pointer-server in the background (same directory as this script).
$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$Bin = Join-Path $Root 'pointer-server.exe'
$PidFile = Join-Path $Root '.pointer-server.pid'
$LogFile = Join-Path $Root 'pointer-server.log'

if (-not (Test-Path $Bin)) {
  Write-Error "[pointer-server] Binary not found: $Bin"
}

if (Test-Path $PidFile) {
  $existingPid = (Get-Content $PidFile -Raw).Trim()
  if ($existingPid -and (Get-Process -Id $existingPid -ErrorAction SilentlyContinue)) {
    Write-Host "[pointer-server] Already running (PID $existingPid)."
    exit 0
  }
  Remove-Item $PidFile -Force
}

# local 档位在 Windows 上没有目录沙箱可用：只提示，不阻断启动（容器档位照常）。
Write-Host "[pointer-server] 提示: Windows 上 local 档位不可用（无目录沙箱），请使用 headless/desktop 档位。"

$proc = Start-Process -FilePath $Bin -WorkingDirectory $Root -WindowStyle Hidden `
  -RedirectStandardOutput $LogFile -RedirectStandardError $LogFile -PassThru
Set-Content -Path $PidFile -Value $proc.Id -NoNewline
Write-Host "[pointer-server] Started (PID $($proc.Id))."
Write-Host "[pointer-server] Log: $LogFile"
