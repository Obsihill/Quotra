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
