$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if ($PSVersionTable.PSVersion.Major -lt 7 -or -not $IsWindows) {
    throw 'PowerShell 7 or later on Windows is required.'
}

$watchdog = [int]$env:ADLAMRUB_SHELL_WATCHDOG
if ($watchdog -lt 3 -or $watchdog -gt 122) {
    throw 'Invalid watchdog interval.'
}

$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ('adlamrub-' + [guid]::NewGuid().ToString('N'))
[System.IO.Directory]::CreateDirectory($scratch) | Out-Null
$bundle = Join-Path $scratch 'snapshot.tar'
$encoded = [Console]::In.ReadToEnd()
[System.IO.File]::WriteAllBytes($bundle, [Convert]::FromBase64String($encoded))
& "$env:SystemRoot\System32\tar.exe" -xf $bundle -C $scratch
if ($LASTEXITCODE -ne 0) { throw 'Could not extract the workspace snapshot.' }
Remove-Item -LiteralPath $bundle

$scriptFile = Join-Path $scratch 'command.ps1'
$workingDirectory = Join-Path $scratch 'work'
$executable = [Environment]::ProcessPath
$start = [System.Diagnostics.ProcessStartInfo]::new($executable)
$start.UseShellExecute = $false
$start.WorkingDirectory = $workingDirectory
foreach ($arg in @('-NoLogo', '-NoProfile', '-NonInteractive', '-OutputFormat', 'Text', '-ExecutionPolicy', 'Bypass', '-File', $scriptFile)) {
    $start.ArgumentList.Add($arg)
}
$start.Environment.Clear()
$start.Environment['SystemRoot'] = $env:SystemRoot
$start.Environment['ProgramFiles'] = $env:ProgramFiles
$dotnetRoot = Join-Path $env:ProgramFiles 'dotnet'
if (Test-Path -LiteralPath (Join-Path $dotnetRoot 'host\fxr') -PathType Container) {
    $start.Environment['DOTNET_ROOT'] = $dotnetRoot
}
$start.Environment['PATH'] = "$(Split-Path -Parent $executable);$env:SystemRoot\System32;$env:SystemRoot"
$start.Environment['TEMP'] = $scratch
$start.Environment['TMP'] = $scratch
$start.Environment['USERPROFILE'] = $scratch
$start.Environment['POWERSHELL_TELEMETRY_OPTOUT'] = '1'
$process = [System.Diagnostics.Process]::Start($start)
try {
    if (-not $process.WaitForExit($watchdog * 1000)) {
        $process.Kill($true)
        $process.WaitForExit()
        exit 124
    }
    exit $process.ExitCode
} finally {
    $process.Dispose()
}
