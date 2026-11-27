# C:\heron\agent-on-one-cpu.ps1
#
# A workaround for a bug in viosock, the driver the Incus agent is reached through, as
# shipped in virtio-win 0.1.302. When two processors run the driver's code at the same
# moment it can lose an incoming connection, and from then on the agent never answers
# again. Measured on a machine with four processors: deaf after about ten commands, or
# at once when two commands ran side by side. With one processor: never.
# The driver's source was fixed in autumn 2026 ("Set accept-path event bits under
# StateLock" and the changes after it), but no virtio-win with the fix is out yet.
#
# Until then everything that enters the driver stays on processor 0: its interrupts
# (a registry setting) and the agent (the loop at the end). Either one alone was not
# enough. Commands are not held back: run.ps1 gives each one every processor.
#
# heron-setup.ps1 calls this once with -Install, which also makes Windows start it at
# every boot. With a fixed driver, delete this file, that call, the two affinity lines in
# run.ps1, and the two checks after the first in config.toml's `ready` for windows-11.
param([switch]$Install)

$socket = @()
foreach ($attempt in 1..10) {
    $socket = @(Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object InstanceId -Like 'PCI\VEN_1AF4&DEV_1053*')
    if ($socket.Count -gt 0) { break }
    Start-Sleep -Seconds 1
}

$needsReboot = $false
if ($socket.Count -eq 0) {
    Write-Warning "Virtio socket device (PCI\VEN_1AF4&DEV_1053*) not found; skipping interrupt affinity policy."
} else {
    foreach ($dev in @($socket)) {
        $key = "HKLM:\SYSTEM\CurrentControlSet\Enum\$($dev.InstanceId)\Device Parameters\Interrupt Management\Affinity Policy"
        # Windows keeps this setting per slot the device sits in, so it is also missing when a
        # sandbox has the device somewhere else than the machine the image was built on.
        $missing = (Get-ItemProperty -Path $key -ErrorAction SilentlyContinue).DevicePolicy -ne 4
        if ($missing) {
            New-Item -Force -Path $key | Out-Null
            Set-ItemProperty -Path $key -Name DevicePolicy -Type DWord -Value 4  # 4: only the processors named next
            Set-ItemProperty -Path $key -Name AssignmentSetOverride -Type Binary -Value ([byte[]](1))  # bit 0: processor 0
            if ((Get-ItemProperty -Path $key -ErrorAction SilentlyContinue).DevicePolicy -eq 4) {
                $needsReboot = $true
            }
        }
    }
}

if ($Install) {
    $action = New-ScheduledTaskAction -Execute powershell.exe -Argument "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0 -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName 'Heron agent on one processor' -User SYSTEM -RunLevel Highest -Force `
        -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) -Settings $settings | Out-Null
    return
}

# Windows reads the setting when the device starts.
if ($needsReboot) {
    Restart-Computer -Force
    exit 0
}

# Incus starts the agent anew at every boot. Catch it at once, then keep an eye on it.
$booted = Get-Date
while ($true) {
    Get-Process incus-agent -ErrorAction SilentlyContinue |
        Where-Object { $_.ProcessorAffinity -ne 1 } |
        ForEach-Object { $_.ProcessorAffinity = 1 }
    if (((Get-Date) - $booted).TotalMinutes -lt 2) { Start-Sleep -Milliseconds 50 } else { Start-Sleep -Seconds 2 }
}
