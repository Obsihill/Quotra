param([Parameter(Mandatory)][string]$Installer, [string]$PreviousInstaller)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or -not $env:RUNNER_TEMP) {
    throw 'Run this installation test on a disposable Windows CI runner.'
}
$target = Join-Path $env:RUNNER_TEMP ("quotra-install-" + [guid]::NewGuid().ToString('N'))
$exe = Join-Path $target 'quotra-widget.exe'
$uninstall = Join-Path $target 'unins000.exe'

function Invoke-CheckedProcess([string]$File, [string[]]$Arguments, [int]$Seconds) {
    $process = Start-Process -FilePath $File -ArgumentList $Arguments -WindowStyle Hidden -PassThru
    if (-not $process.WaitForExit($Seconds * 1000)) {
        Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
        throw "Timed out running $File"
    }
    if ($process.ExitCode -ne 0) { throw "$File exited with code $($process.ExitCode)." }
}

function Test-InstalledClaudeCollector {
    $claudeProfile = Join-Path $target 'synthetic-claude-home'
    New-Item -ItemType Directory -Path $claudeProfile | Out-Null
    Set-Content -LiteralPath (Join-Path $claudeProfile '.credentials.json') -Value '{"claudeAiOauth":{"accessToken":"synthetic-only"}}' -Encoding ascii
    $reset = [DateTimeOffset]::UtcNow.AddHours(1).ToUnixTimeSeconds()
    $payload = @{ session_id = 'installer-smoke'; rate_limits = @{ five_hour = @{ used_percentage = 23.5; resets_at = $reset } } } | ConvertTo-Json -Compress -Depth 5
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = Join-Path $env:SystemRoot 'System32/WindowsPowerShell/v1.0/powershell.exe'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    foreach ($arg in @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'RemoteSigned', '-File', (Join-Path $target 'claude-statusline.ps1'), '-ClaudeHome', $claudeProfile)) {
        $start.ArgumentList.Add($arg)
    }
    $collector = [Diagnostics.Process]::Start($start)
    try {
        $collector.StandardInput.WriteLine($payload)
        $collector.StandardInput.Close()
        if (-not $collector.WaitForExit(30000)) { $collector.Kill($true); throw 'Claude statusline collector timed out.' }
        if ($collector.ExitCode -ne 0) { throw "Claude statusline collector exited with code $($collector.ExitCode)." }
    } finally { $collector.Dispose() }
    $sample = Get-Content -LiteralPath (Join-Path $claudeProfile 'quotra/statusline-usage.json') -Raw | ConvertFrom-Json
    if ($sample.five_hour.used_percentage -ne 23.5 -or $sample.five_hour.resets_at -ne $reset) {
        throw 'Installed Claude statusline collector did not record the expected quota.'
    }
    Write-Output 'Installed Claude statusline collector passed with a synthetic quota.'
}

$installArgs = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/DIR=`"$target`"")
try {
    $initial = if ($PreviousInstaller) { $PreviousInstaller } else { $Installer }
    Invoke-CheckedProcess (Resolve-Path -LiteralPath $initial).Path $installArgs 240
    Invoke-CheckedProcess $exe @('--smoke-test') 60
    $marker = Join-Path $target 'upgrade-marker.txt'
    Set-Content -LiteralPath $marker -Value 'keep'
    Invoke-CheckedProcess (Resolve-Path -LiteralPath $Installer).Path $installArgs 240
    if ((Get-Content -LiteralPath $marker -Raw).Trim() -ne 'keep') { throw 'Upgrade erased existing data.' }
    Invoke-CheckedProcess $exe @('--smoke-test') 60
    Test-InstalledClaudeCollector
    $uninstallLog = Join-Path $env:RUNNER_TEMP 'quotra-rust-uninstall.log'
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$uninstallLog`"")
    # Inno Setup can hand off removal to a child process in a temporary directory.
    $removal = Start-Process -FilePath $uninstall -ArgumentList $arguments -WindowStyle Hidden -PassThru -Wait
    if (Test-Path -LiteralPath $uninstallLog) { Get-Content -LiteralPath $uninstallLog }
    if ($removal.ExitCode -ne 0) { throw "Uninstall exited with code $($removal.ExitCode)." }
    if (Test-Path -LiteralPath $exe) { throw 'Uninstall left the executable installed.' }
} finally {
    if (Test-Path -LiteralPath $uninstall) {
        try { Invoke-CheckedProcess $uninstall @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') 90 }
        catch { Write-Warning "Cleanup failed: $_" }
    }
}
