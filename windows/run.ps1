# C:\heron\run.ps1 <seconds> <command>
#
# Runs one PowerShell command with a time limit, for the sandbox server.
# <command> is the text of the command as base64 of UTF-16: quotes and line breaks in it
# survive the trip from Linux untouched.
#
# When the time is up, the command and everything it started are killed and this script
# exits with 124, the same number `timeout` uses on Linux.
param(
    [Parameter(Mandatory)][int]$Seconds,
    [Parameter(Mandatory)][string]$Command
)

# The Incus agent, which started this script, is kept on one processor (agent-on-one-cpu.ps1
# says why) and a program inherits that from the one that starts it. A command gets them all.
$everyProcessor = [IntPtr]((1L -shl [Environment]::ProcessorCount) - 1)
[Diagnostics.Process]::GetCurrentProcess().ProcessorAffinity = $everyProcessor

$text = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Command))
# First line: no progress bars, UTF-8 output, and reset native exit code / error stack.
# It stays one line so that the line numbers in error messages are off by exactly one.
# Last line: preserve the exit code of the last command. In PowerShell 5.1, redirecting
# native stderr with `2>&1` sets `$? = $false` and pushes a `NativeCommandError` /
# `NativeCommandErrorMessage` `RemoteException` into `$Error` even when the native process
# exited 0. Checking `$LASTEXITCODE` (nonzero) and distinguishing native stderr records
# from real cmdlet failures keeps `native-cmd 2>&1` working without masking failed cmdlets.
$script = @"
`$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = `$OutputEncoding = New-Object Text.UTF8Encoding `$false; `$global:LASTEXITCODE = `$null; `$Error.Clear()
$text
if (`$?) { exit 0 } elseif (`$null -ne `$global:LASTEXITCODE -and `$global:LASTEXITCODE -ne 0) { exit `$global:LASTEXITCODE } elseif (`$Error.Count -gt 0 -and `$Error[0].Exception -is [Management.Automation.RemoteException] -and `$Error[0].FullyQualifiedErrorId -match '^NativeCommandError') { exit 0 } else { exit 1 }
"@
# The command is run from a file. Handed over on the command line instead, PowerShell would
# write its error messages as XML.
$ErrorActionPreference = 'Stop'
$file = Join-Path ([IO.Path]::GetTempPath()) "heron-command-$PID.ps1"
[IO.File]::WriteAllText($file, $script, (New-Object Text.UTF8Encoding $true))

$psi = New-Object Diagnostics.ProcessStartInfo
$psi.FileName = 'powershell.exe'
$psi.Arguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`""
$psi.UseShellExecute = $false
# No console of its own: with one, what the command prints would go to that console, which
# nobody sees, instead of to this script's output, which the Incus agent reads.
$psi.CreateNoWindow = $false

$child = $null
try {
    $child = [Diagnostics.Process]::Start($psi)
    if ($child.WaitForExit($Seconds * 1000)) {
        $code = $child.ExitCode
    } else {
        $ErrorActionPreference = 'Continue'
        taskkill.exe /T /F /PID $($child.Id) 2>&1 | Out-Null
        $null = $child.WaitForExit(5000)
        $code = 124
    }
} finally {
    if ($child) { $child.Dispose() }
    Remove-Item -Path $file -Force -ErrorAction SilentlyContinue
}
exit $code
