param([string] $ClaudeHome)

$ErrorActionPreference = 'Stop'
$collector = Join-Path $PSScriptRoot 'quotra-statusline-cli.exe'
# The native helper consumes Claude Code's stdin directly.
if ($ClaudeHome) {
    & $collector collect --home $ClaudeHome
} else {
    & $collector collect-default
}
exit $LASTEXITCODE
