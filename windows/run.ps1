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
# First line: no progress bars, and text comes out as UTF-8, which is what the server reads.
# It stays one line so that the line numbers in error messages are off by exactly one.
# Last line: the exit code is that of the last program run. PowerShell alone would turn
# every failure into 1.
$script = @"
`$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = `$OutputEncoding = New-Object Text.UTF8Encoding `$false
$text
if (`$?) { exit 0 } elseif (`$LASTEXITCODE) { exit `$LASTEXITCODE } else { exit 1 }
"@
# The command is run from a file. Handed over on the command line instead, PowerShell would
# write its error messages as XML.
$file = Join-Path ([IO.Path]::GetTempPath()) "heron-command-$PID.ps1"
[IO.File]::WriteAllText($file, $script, (New-Object Text.UTF8Encoding $true))

$arguments = '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $file
$child = Start-Process -FilePath powershell.exe -ArgumentList $arguments -NoNewWindow -PassThru
$null = $child.Handle  # keeps the exit code readable after the process has ended
if ($child.WaitForExit($Seconds * 1000)) {
    $code = $child.ExitCode
} else {
    taskkill.exe /T /F /PID $child.Id | Out-Null
    $code = 124
}
Remove-Item -Path $file -ErrorAction SilentlyContinue
exit $code
