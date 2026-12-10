param([Parameter(Mandatory)][version]$CurrentVersion)

$ErrorActionPreference = 'Stop'
$mutex = [Threading.Mutex]::new($false, 'Local\QuotraUpdateNotification')
$owned = $false
try {
    try { $owned = $mutex.WaitOne(0) }
    catch [Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) { return }

    $repo = 'Obsihill/Quotra'
    $releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases?per_page=30" -TimeoutSec 15
    $versions = foreach ($release in $releases) {
        if ($release.draft -or $release.prerelease -or $release.tag_name -cnotmatch '^rust-v((?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4}))$') { continue }
        $version = [version]$Matches[1]
        if ($version -le $CurrentVersion) { continue }
        $name = "Quotra-Rust-Setup-$version-win-x64.exe"
        if ($release.assets | Where-Object { $_.name -ceq $name -and $_.state -eq 'uploaded' }) { $version }
    }
    $latest = $versions | Sort-Object -Descending | Select-Object -First 1
    if (-not $latest) { return }

    Add-Type -AssemblyName System.Windows.Forms
    $answer = [Windows.Forms.MessageBox]::Show(
        "Quotra $latest is available. Open the release page on GitHub?",
        'Quotra update', 'YesNo', 'Information', 'Button2')
    if ($answer -eq 'Yes') {
        Start-Process "https://github.com/$repo/releases/tag/rust-v$latest"
    }
} catch {
    # An unavailable update check must not interrupt startup.
} finally {
    if ($owned) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
}
