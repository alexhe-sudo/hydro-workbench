# Explicit test setup only. Never called by the desktop app or build scripts.
[CmdletBinding()]
param([string]$SourceFile)
$ErrorActionPreference = 'Stop'
$expected = 'B13771411BBD35EC0E30AE357B9D47536114A809235024E6183F6F04FEC3DF2E'
$url = 'https://raw.githubusercontent.com/USEPA/swmm-nrtestsuite/f3fa3e903581edbf8bf7d4a1c676c9b3b326ff94/public/examples/Example1.inp'
$dir = Join-Path (Split-Path -Parent $PSScriptRoot) 'fixtures/0a4'
$dest = Join-Path $dir 'Example1.inp'
function Test-ExampleOneHash([string]$Path) {
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash -ne $expected) {
        throw 'Example1.inp SHA-256 mismatch. No file was replaced.'
    }
}
if (Test-Path -LiteralPath $dest) {
    Test-ExampleOneHash $dest
    Write-Output 'Example1.inp already verified.'
    return
}
$temp = [IO.Path]::GetTempFileName()
try {
    if ($SourceFile) {
        Copy-Item -LiteralPath $SourceFile -Destination $temp -Force
    } else {
        Invoke-WebRequest -Uri $url -UseBasicParsing -OutFile $temp
    }
    Test-ExampleOneHash $temp
    [void][IO.Directory]::CreateDirectory($dir)
    [IO.File]::Copy($temp, $dest, $false)
    Write-Output 'Example1.inp verified and installed.'
} finally {
    Remove-Item -LiteralPath $temp -Force
}
