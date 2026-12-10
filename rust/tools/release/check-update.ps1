param([Parameter(Mandatory)][string]$CurrentVersion)

$ErrorActionPreference = 'Stop'
$app = Join-Path $PSScriptRoot 'quotra-widget.exe'
$sender = Get-AuthenticodeSignature -LiteralPath $app
if ($sender.Status -ne 'Valid') { return }

$mutex = [Threading.Mutex]::new($false, 'Local\QuotraRustUpdate')
$owned = $false
$download = $null
try {
    try { $owned = $mutex.WaitOne(0) }
    catch [Threading.AbandonedMutexException] { $owned = $true }
    if (-not $owned) { return }
    $repo = 'Obsihill/Quotra'
    $releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases?per_page=30" -TimeoutSec 15
    $candidate = foreach ($release in $releases) {
        if ($release.draft -or $release.prerelease -or $release.tag_name -cnotmatch '^rust-v((?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4})\.(?:0|[1-9][0-9]{0,4}))$') { continue }
        $version = [version]$Matches[1]
        if ($version -le [version]$CurrentVersion) { continue }
        $name = "Quotra-Rust-Setup-$version-win-x64.exe"
        $url = "https://github.com/$repo/releases/download/rust-v$version/$name"
        $assets = @($release.assets | Where-Object { $_.name -ceq $name -and $_.browser_download_url -ceq $url -and $_.state -eq 'uploaded' })
        if ($assets.Count -eq 1) { [pscustomobject]@{ Version = $version; Url = $url; Name = $name } }
    }
    $update = $candidate | Sort-Object Version -Descending | Select-Object -First 1
    if (-not $update) { return }
    Add-Type -AssemblyName System.Windows.Forms
    $answer = [Windows.Forms.MessageBox]::Show(
        "Install Quotra $($update.Version)? The installer may close the running widget.",
        'Quotra update', 'YesNo', 'Information', 'Button2')
    if ($answer -ne 'Yes') { return }
    $download = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString() + '.exe')
    Invoke-WebRequest -Uri $update.Url -OutFile $download -TimeoutSec 180 -UseBasicParsing
    $signature = Get-AuthenticodeSignature -LiteralPath $download
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -cne $sender.SignerCertificate.Thumbprint) {
        throw 'The installer signature does not match the installed Quotra publisher certificate.'
    }
    if ([Diagnostics.FileVersionInfo]::GetVersionInfo($download).FileVersionRaw -ne [version]"$($update.Version).0") {
        throw 'The signed installer version does not match the selected release.'
    }
    $setup = Start-Process -FilePath $download -WindowStyle Normal -PassThru -Wait
    if ($setup.ExitCode -ne 0) { throw "Setup exited with code $($setup.ExitCode)." }
} catch {
    if ($download) { [void][Windows.Forms.MessageBox]::Show('The Quotra update could not be installed.', 'Quotra update') }
} finally {
    if ($download) { Remove-Item -LiteralPath $download -Force -ErrorAction SilentlyContinue }
    if ($owned) { $mutex.ReleaseMutex() }
    $mutex.Dispose()
}
