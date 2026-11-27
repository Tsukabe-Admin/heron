# Runs once, at the first log-on of a freshly installed Windows, started by autounattend.xml
# from the answer disc. Sets the clock, installs the drivers and the Incus agent, applies a
# few settings, and powers the machine off. build-image.sh waits for that power-off.
#
# Everything it prints goes to C:\heron\setup.log.

$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path C:\heron | Out-Null
Start-Transcript -Path C:\heron\setup.log -Force | Out-Null
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Find-Disc([string]$File) {
    foreach ($volume in Get-Volume | Where-Object DriveLetter) {
        $root = "$($volume.DriveLetter):"
        if (Test-Path "$root\$File") { return $root }
    }
}

try {
    # 1. The clock. Incus shows a Windows guest the host's local time, and Windows works out
    #    world time from that and its time zone. With a zone other than the host's, the guest's
    #    clock is hours off, and the agent then rejects the host's certificate as "not valid
    #    yet". Windows names zones differently; its own copy of the ICU library translates.
    $hostZone = (Get-Content -Raw "$here\host-timezone.txt").Trim()
    if ([string]::IsNullOrWhiteSpace($hostZone)) {
        throw "host-timezone.txt is empty"
    }
    Add-Type -Namespace Heron -Name Icu -MemberDefinition @'
[DllImport("icu.dll", CharSet = CharSet.Unicode)]
public static extern int ucal_getWindowsTimeZoneID(string id, int length, System.Text.StringBuilder windowsId, int capacity, ref int status);
'@
    $zone = New-Object Text.StringBuilder 128
    $status = 0
    [Heron.Icu]::ucal_getWindowsTimeZoneID($hostZone, -1, $zone, $zone.Capacity, [ref]$status) | Out-Null
    if ($status -gt 0 -or $zone.Length -eq 0) {
        throw "Failed to translate timezone '$hostZone' via ICU (status=$status, zone='$zone')"
    }
    Write-Host "time zone: $hostZone is '$zone' here"
    # Until now the zone was UTC, so the time on the wall is already the host's: keep it.
    $wallClock = Get-Date
    Set-TimeZone -Id $zone.ToString()
    Set-Date -Date $wallClock | Out-Null
    Write-Host "world time is now $((Get-Date).ToUniversalTime().ToString('u'))"

    # 2. Drivers from the virtio-win disc. Windows has none of its own for the network card, for
    #    the controller the agent's disc sits on, or for the socket the agent talks through.
    $virtio = Find-Disc 'virtio-win_license.txt'
    if (-not $virtio) {
        throw "virtio-win disc not found"
    }
    Write-Host "virtio-win disc: $virtio"
    Get-ChildItem "$virtio\" -Directory | ForEach-Object {
        $drivers = Join-Path $_.FullName 'w11\amd64'
        if (Test-Path $drivers) {
            Write-Host "--- $($_.Name)"
            pnputil.exe /add-driver "$drivers\*.inf" /install
            # 259: no device in this machine uses the driver, which is so for most of the
            # disc (the machine is built without a network card). 3010: installed, wants a restart.
            if ($LASTEXITCODE -notin 0, 259, 3010) {
                throw "pnputil.exe failed for $($_.Name) with exit code $LASTEXITCODE"
            }
        }
    }

    # 3. The Incus agent: what lets the host run commands and copy files. Its disc only shows up
    #    once the controller's driver from step 2 is working.
    $agent = $null
    foreach ($attempt in 1..30) {
        $agent = Get-Volume | Where-Object { $_.FileSystemLabel -eq 'incus-agent' -and $_.DriveLetter } | Select-Object -First 1
        if ($agent) { break }
        Start-Sleep -Seconds 2
    }
    if (-not $agent) {
        throw "incus-agent disc not found after waiting"
    }
    Write-Host "incus-agent disc: $($agent.DriveLetter)"
    $global:LASTEXITCODE = 0
    & "$($agent.DriveLetter):\install.ps1"
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
        throw "incus-agent install.ps1 failed with exit code $LASTEXITCODE"
    }

    # 4. Settings for a machine nobody sits at. One that Windows refuses is said, not fatal.
    foreach ($setting in @('/hibernate', 'off'), @('/change', 'standby-timeout-ac', '0'), @('/change', 'monitor-timeout-ac', '0')) {
        powercfg.exe @setting
        if ($LASTEXITCODE -ne 0) { Write-Warning "powercfg $setting failed ($LASTEXITCODE)" }
    }
    Set-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem' -Name LongPathsEnabled -Value 1
    # Scripts made in the sandbox may run. Written straight to the registry: Set-ExecutionPolicy
    # complains that this very script was started with another policy.
    Set-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\PowerShell\1\ShellIds\Microsoft.PowerShell' -Name ExecutionPolicy -Value RemoteSigned
    # A sandbox lives for hours at most; an update must not start in the middle of a build.
    New-Item -Force -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU' | Out-Null
    Set-ItemProperty -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU' -Name NoAutoUpdate -Value 1

    # 5. The script every command from the server is run through, and the workaround that keeps
    #    the agent reachable (agent-on-one-cpu.ps1 explains it).
    Copy-Item -Path "$here\run.ps1", "$here\agent-on-one-cpu.ps1" -Destination C:\heron -Force
    if (-not (Test-Path 'C:\heron\run.ps1')) {
        throw "C:\heron\run.ps1 missing after copy"
    }
    & C:\heron\agent-on-one-cpu.ps1 -Install

    $services = @(Get-Service VirtioSocketWSP, Incus-Agent)
    $services | Format-Table Name, Status, StartType
    if ($services.Count -lt 2) {
        throw "Expected VirtioSocketWSP and Incus-Agent services to be registered"
    }

    Stop-Transcript | Out-Null
    shutdown.exe /s /t 5 /f
} catch {
    # Not Write-Error: with 'Stop' it would end the script here, before the lines below.
    Write-Host "FAILED: $_"
    try { Stop-Transcript | Out-Null } catch {}
    exit 1
}
