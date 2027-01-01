# Sets the level of one SingStar microphone without touching the other.
#
#   .\red-mic.ps1               show both levels, change nothing
#   .\red-mic.ps1 -Level 6      set the red microphone to +6 dB
#   .\red-mic.ps1 -Level 6 -Channel 1  the same, when red is on channel 1
#
# +6 dB doubles the signal. The limit is +15 dB, because more level also means more howling.
[CmdletBinding()]
param(
    [ValidateRange(-30, 15)] [Nullable[double]] $Level,
    [ValidateSet(1, 2)] [int] $Channel = 2,
    [string] $Device = 'USBMIC'
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class DeviceEnumerator {}

[ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator {
    void Unused1(); void Unused2();
    void GetDevice([MarshalAs(UnmanagedType.LPWStr)] string id, out IMMDevice device);
}

[ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice {
    void Activate(ref Guid iid, int context, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
}

// The order of these methods is fixed by Windows.
[ComImport, Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioEndpointVolume {
    void Unused1(); void Unused2();
    void GetChannelCount(out uint n);
    void Unused3(); void Unused4(); void Unused5(); void Unused6();
    void SetChannelVolumeLevel(uint channel, float db, IntPtr context);
    void Unused7();
    void GetChannelVolumeLevel(uint channel, out float db);
}

public static class MicLevel {
    static IAudioEndpointVolume Open(string id) {
        IMMDevice device; object o;
        Guid iid = typeof(IAudioEndpointVolume).GUID;
        ((IMMDeviceEnumerator)new DeviceEnumerator()).GetDevice(id, out device);
        device.Activate(ref iid, 23, IntPtr.Zero, out o);
        return (IAudioEndpointVolume)o;
    }
    public static float[] Get(string id) {
        IAudioEndpointVolume v = Open(id);
        uint n; v.GetChannelCount(out n);
        float[] levels = new float[n];
        for (uint i = 0; i < n; i++) v.GetChannelVolumeLevel(i, out levels[i]);
        return levels;
    }
    public static void Set(string id, uint channel, float db) {
        Open(id).SetChannelVolumeLevel(channel, db, IntPtr.Zero);
    }
}
'@

$found = @(Get-PnpDevice -PresentOnly -Class AudioEndpoint |
    Where-Object { $_.FriendlyName -like "*$Device*" -and $_.InstanceId -like '*{0.0.1.*' })
if ($found.Count -ne 1) {
    Write-Host "Expected one microphone named '$Device', found $($found.Count). Is the SingStar adapter plugged in?"
    exit 1
}
$id = ($found[0].InstanceId -replace '^SWD\\MMDEVAPI\\', '').ToLower()

function Show-Level([string] $label) {
    $levels = [MicLevel]::Get($id)
    Write-Host ("{0,-7} channel 1: {1,5:0.0} dB   channel 2: {2,5:0.0} dB" -f $label, $levels[0], $levels[1])
}

if ([MicLevel]::Get($id).Count -ne 2) {
    Write-Host 'This microphone does not have two channels.'
    exit 1
}
if ($null -eq $Level) {
    Show-Level 'Now'
    exit 0
}
Show-Level 'Before'
[MicLevel]::Set($id, $Channel - 1, $Level)
Show-Level 'After'
