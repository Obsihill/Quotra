param([Parameter(Mandatory)][string]$OutputFile, [switch]$Install)
$ErrorActionPreference = 'Stop'
Invoke-WebRequest -Uri 'https://aka.ms/windowsappsdk/2.7/2.7.2/windowsappruntimeinstall-x64.exe' -OutFile $OutputFile
$signature = Get-AuthenticodeSignature -LiteralPath $OutputFile
if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(?:^|, )CN=Microsoft Corporation(?:,|$)') {
    throw 'Windows App Runtime signature validation failed.'
}
if ($Install) {
    $process = Start-Process -FilePath $OutputFile -ArgumentList '--quiet' -WindowStyle Hidden -PassThru
    if (-not $process.WaitForExit(180000)) {
        Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
        throw 'Windows App Runtime installation timed out.'
    }
    if ($process.ExitCode -ne 0) { throw "Windows App Runtime installation failed: $($process.ExitCode)" }
}
