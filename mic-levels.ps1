# A window with one level slider for each SingStar microphone. Open it with mic-levels.cmd.
# Channel 1 is the blue microphone and channel 2 the red one. Changes are heard at once.
# Windows stores the levels itself. Opening the window changes nothing.
#
# "Balance automatically" plays a short noise through the speaker chosen in Karaoke Mic and evens
# out what the two microphones hear. Both must be side by side, at the same distance from the speaker.
param([switch] $LoadOnly)
$ErrorActionPreference = 'Stop'
$DeviceName = 'USBMIC'
$MinDb = -30
$MaxDb = 15 # the adapter goes to +24, but that mostly adds howling

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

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

[StructLayout(LayoutKind.Sequential)]
struct ClientProperties { public uint Size; public int Offload; public int Category; public int Options; }

[ComImport, Guid("726778CD-F60A-4EDA-82DE-E47610CD78AA"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioClient2 {
    void Initialize(int shareMode, int flags, long duration, long period, IntPtr format, IntPtr session);
    void GetBufferSize(out uint frames);
    void Unused1();
    void GetCurrentPadding(out uint frames);
    void Unused2();
    void GetMixFormat(out IntPtr format);
    void Unused3();
    void Start();
    void Stop();
    void Unused4(); void Unused5();
    void GetService(ref Guid iid, [MarshalAs(UnmanagedType.IUnknown)] out object o);
    void Unused6();
    void SetClientProperties(ref ClientProperties p);
}

[ComImport, Guid("F294ACFC-3146-4483-A7BF-ADDCA7C260E2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioRenderClient {
    void GetBuffer(uint frames, out IntPtr data);
    void ReleaseBuffer(uint frames, int flags);
}

[ComImport, Guid("C8ADBD64-E71E-48A0-A4DE-185C395CD317"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioCaptureClient {
    void GetBuffer(out IntPtr data, out uint frames, out int flags, IntPtr p1, IntPtr p2);
    void ReleaseBuffer(uint frames);
    void GetNextPacketSize(out uint frames);
}

/// Keeps the range of a voice, so hum and rumble do not count.
class VoiceBand {
    double a1, a2, b1, b2, c1, c2, d1, d2;
    readonly double[] hp, lp;
    public VoiceBand(double rate) { hp = Make(300, rate, true); lp = Make(3400, rate, false); }
    static double[] Make(double f, double rate, bool high) {
        double w = 2 * Math.PI * f / rate, cos = Math.Cos(w), alpha = Math.Sin(w) / Math.Sqrt(2), a0 = 1 + alpha;
        double b1 = high ? -(1 + cos) : 1 - cos, b0 = Math.Abs(b1) / 2;
        return new double[] { b0 / a0, b1 / a0, b0 / a0, -2 * cos / a0, (1 - alpha) / a0 };
    }
    public double Next(double x) {
        double y = hp[0] * x + hp[1] * a1 + hp[2] * a2 - hp[3] * b1 - hp[4] * b2;
        a2 = a1; a1 = x; b2 = b1; b1 = y;
        double z = lp[0] * y + lp[1] * c1 + lp[2] * c2 - lp[3] * d1 - lp[4] * d2;
        c2 = c1; c1 = y; d2 = d1; d1 = z;
        return z;
    }
}

/// Runs on its own thread. The window reads Running and Message.
public static class Balance {
    public static volatile bool Running;
    public static volatile string Message = "";
    const double Loudness = 0.08; // of the noise, about -22 dB
    const int Muted = 2;          // AUDCLNT_BUFFERFLAGS_SILENT

    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr window, int id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, StringBuilder text, uint flags, uint ms, out IntPtr result);
    [DllImport("user32.dll")]
    static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);

    class Problem : Exception { public Problem(string text) : base(text) { } }

    public static void Start(string mic, string speaker, int min, int max) {
        if (Running) return;
        Message = "Starting...";
        Running = true;
        Thread t = new Thread(delegate() { Run(mic, speaker, min, max); });
        t.IsBackground = true;
        t.Start();
    }

    /// Presses Start/Stop in Karaoke Mic if the button currently shows `label`.
    static bool Press(string label) {
        IntPtr button = GetDlgItem(FindWindow("KaraokeMic", null), 104), result;
        if (button == IntPtr.Zero) return false;
        StringBuilder text = new StringBuilder(32);
        SendMessageTimeout(button, 0x0D, (IntPtr)32, text, 2, 2000, out result);
        if (text.ToString() != label) return false;
        SendMessageTimeout(button, 0xF5, IntPtr.Zero, IntPtr.Zero, 2, 5000, out result);
        return true;
    }

    static void Run(string mic, string speaker, int min, int max) {
        bool paused = false;
        float[] before = null;
        try {
            before = MicLevels.Get(mic);
            Message = "Stay quiet...";
            paused = Press("Stop");
            Thread.Sleep(300);
            double[] quiet = Listen(mic, speaker, false);
            double difference = 0;
            int lowered = 0; // while measuring, so the noise does not overload a boosted mic
            for (int round = 0; ; round++) {
                Message = round == 0 ? "Listening to the noise. Stay quiet..." : "Checking the result...";
                double[] heard = Listen(mic, speaker, true);
                if (heard[2] > 0.001) {
                    float[] loud = MicLevels.Get(mic);
                    if (lowered >= 18 || Math.Min(loud[0], loud[1]) - 6 < min)
                        throw new Problem("The noise is too loud for the mics. Move them back or turn the speaker down a little.");
                    for (int i = 0; i < 2; i++) {
                        MicLevels.Set(mic, (uint)i, loud[i] - 6);
                        quiet[i] *= Math.Pow(10, -0.6);
                    }
                    lowered += 6;
                    round--;
                    continue;
                }
                double[] level = new double[2];
                for (int i = 0; i < 2; i++) {
                    string name = i == 0 ? "blue" : "red";
                    if (heard[i] < 10 * quiet[i] || heard[i] < 1e-9)
                        throw new Problem("The " + name + " mic did not hear the noise clearly. Move the mics closer or turn the speaker up a little.");
                    level[i] = 10 * Math.Log10(heard[i] - quiet[i]);
                }
                difference = level[0] - level[1];
                if (Math.Abs(difference) <= 0.75 || round == 3) break;
                float[] now = MicLevels.Get(mic);
                int[] next = Next(now[0], now[1], difference, min, max);
                for (int i = 0; i < 2; i++) {
                    MicLevels.Set(mic, (uint)i, next[i]);
                    quiet[i] *= Math.Pow(10, (next[i] - now[i]) / 10);
                }
            }
            if (Math.Abs(difference) > 1.5)
                throw new Problem("Could not balance them. Keep the mics still, side by side, and try again.");
            if (lowered > 0) {
                float[] now = MicLevels.Get(mic);
                float up = Math.Min(lowered, max - Math.Max(now[0], now[1]));
                for (int i = 0; i < 2; i++) MicLevels.Set(mic, (uint)i, now[i] + up);
            }
            Message = String.Format("Balanced: the mics are now within {0:0.0} dB of each other.", Math.Abs(difference));
        } catch (Exception e) {
            if (before != null) {
                try { for (uint i = 0; i < 2; i++) MicLevels.Set(mic, i, before[i]); } catch (Exception) { }
            }
            uint code = (uint)Marshal.GetHRForException(e);
            Message = e is Problem ? e.Message
                : code == 0x8889000A ? "Another program is using the mics or the speaker. Close it and try again."
                : "Could not measure (0x" + code.ToString("X8") + "). Your levels were not changed.";
        } finally {
            if (paused) Press("Start");
            Running = false;
        }
    }

    /// Splits the change between the mics, so the overall loudness stays about the same.
    public static int[] Next(double blue, double red, double difference, int min, int max) {
        int gap = (int)Math.Round(blue - red - difference);
        int b = (int)Math.Round((blue + red + gap) / 2), r = b - gap;
        int over = Math.Max(0, Math.Max(b, r) - max);
        b -= over; r -= over;
        if (Math.Min(b, r) < min)
            throw new Problem("One mic is far quieter than the other. Check its switch, plug and distance.");
        return new int[] { b, r };
    }

    static IAudioClient2 Open(string id, out IntPtr format) {
        IMMDevice device; object o;
        Guid iid = typeof(IAudioClient2).GUID;
        ((IMMDeviceEnumerator)new DeviceEnumerator()).GetDevice(id, out device);
        device.Activate(ref iid, 23, IntPtr.Zero, out o);
        IAudioClient2 client = (IAudioClient2)o;
        ClientProperties p = new ClientProperties();
        p.Size = 16; p.Options = 1; // raw: no automatic gain or noise removal from the driver
        try { client.SetClientProperties(ref p); } catch (COMException) { }
        client.GetMixFormat(out format);
        if (Marshal.ReadInt16(format, 14) != 32) throw new Problem("This sound format is not supported.");
        client.Initialize(0, 0, 2000000, 0, format, IntPtr.Zero);
        return client;
    }

    /// The power each microphone hears in the range of a voice, with or without the noise, and the
    /// share of overloaded samples.
    static double[] Listen(string mic, string speaker, bool noise) {
        IntPtr inFormat, outFormat;
        object o;
        IAudioClient2 input = Open(mic, out inFormat), output = Open(speaker, out outFormat);
        int channels = Marshal.ReadInt16(inFormat, 2), rate = Marshal.ReadInt32(inFormat, 4);
        int outChannels = Marshal.ReadInt16(outFormat, 2), outRate = Marshal.ReadInt32(outFormat, 4);
        Marshal.FreeCoTaskMem(inFormat);
        Marshal.FreeCoTaskMem(outFormat);
        if (channels != 2) throw new Problem("Windows has the adapter in 1-channel mode. Choose a 2-channel format first.");
        Guid iid = typeof(IAudioCaptureClient).GUID;
        input.GetService(ref iid, out o);
        IAudioCaptureClient reader = (IAudioCaptureClient)o;
        iid = typeof(IAudioRenderClient).GUID;
        output.GetService(ref iid, out o);
        IAudioRenderClient writer = (IAudioRenderClient)o;
        uint size; output.GetBufferSize(out size);

        VoiceBand shape = new VoiceBand(outRate);
        VoiceBand[] band = { new VoiceBand(rate), new VoiceBand(rate) };
        Random random = new Random(1);
        double[] sum = new double[2];
        float[] block = new float[0];
        long played = 0, taken = 0, counted = 0, clipped = 0;
        long skip = rate * 6 / 10, end = rate * (noise ? 26 : 16) / 10;
        DateTime limit = DateTime.UtcNow.AddSeconds(6);
        output.Start();
        input.Start();
        try {
            while (taken < end) {
                if (DateTime.UtcNow > limit) throw new Problem("The mics send no sound. Unplug the adapter, plug it in and try again.");
                uint waiting; output.GetCurrentPadding(out waiting);
                uint free = size - waiting;
                if (free > 0) {
                    IntPtr data; writer.GetBuffer(free, out data);
                    if (noise) {
                        if (block.Length != free * outChannels) block = new float[free * outChannels];
                        for (int i = 0; i < free; i++, played++) {
                            double fade = Math.Min(1, played / (0.2 * outRate));
                            // white noise has a power of 1/3, and the band keeps about 13 % of it
                            double x = shape.Next(random.NextDouble() * 2 - 1) / 0.21 * Loudness * fade;
                            for (int c = 0; c < outChannels; c++) block[i * outChannels + c] = c < 2 ? (float)Math.Max(-0.5, Math.Min(0.5, x)) : 0;
                        }
                        Marshal.Copy(block, 0, data, block.Length);
                    }
                    writer.ReleaseBuffer(free, noise ? 0 : Muted);
                }
                uint packet; reader.GetNextPacketSize(out packet);
                while (packet > 0) {
                    IntPtr data; uint frames; int flags;
                    reader.GetBuffer(out data, out frames, out flags, IntPtr.Zero, IntPtr.Zero);
                    float[] samples = new float[frames * 2];
                    if ((flags & Muted) == 0) Marshal.Copy(data, samples, 0, samples.Length);
                    reader.ReleaseBuffer(frames);
                    for (int i = 0; i < frames; i++, taken++) {
                        for (int c = 0; c < 2; c++) {
                            float x = samples[2 * i + c];
                            double y = band[c].Next(x);
                            if (taken >= skip) { sum[c] += y * y; if (Math.Abs(x) > 0.98) clipped++; }
                        }
                        if (taken >= skip) counted++;
                    }
                    reader.GetNextPacketSize(out packet);
                }
                Thread.Sleep(5);
            }
        } finally {
            input.Stop();
            output.Stop();
            Marshal.ReleaseComObject(input);
            Marshal.ReleaseComObject(output);
        }
        return new double[] { sum[0] / counted, sum[1] / counted, clipped / (2.0 * counted) };
    }
}

public static class MicLevels {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();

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

function Find-Mic {
    $root = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture'
    foreach ($key in Get-ChildItem $root) {
        if ($key.GetValue('DeviceState') -ne 1) { continue } # 1 = connected and enabled
        $name = (Get-ItemProperty "$($key.PSPath)\Properties").'{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
        if ($name -like "*$DeviceName*") { return "{0.0.1.00000000}.$($key.PSChildName)" }
    }
}

# The speaker chosen in Karaoke Mic.
function Find-Speaker {
    $root = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
    $settings = "$env:APPDATA\karaoke-mic\settings.txt"
    if (Test-Path $settings) {
        $id = @(Get-Content $settings)[1]
        $key = "$root\$($id -replace '^.*\}\.', '')"
        if ($id -and (Test-Path $key) -and (Get-Item $key).GetValue('DeviceState') -eq 1) { return $id }
    }
}

if ($LoadOnly) { return } # for tests

[void][MicLevels]::SetProcessDPIAware()
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

$screen = [System.Drawing.Graphics]::FromHwnd([IntPtr]::Zero)
$scale = $screen.DpiX / 96
$screen.Dispose()
function Set-Box($control, $x, $y, $w, $h) {
    $control.SetBounds([int]($x * $scale), [int]($y * $scale), [int]($w * $scale), [int]($h * $scale))
}

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Mic levels'
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)
$form.BackColor = [System.Drawing.Color]::White
$form.FormBorderStyle = 'FixedSingle'
$form.MaximizeBox = $false
$form.StartPosition = 'CenterScreen'
$form.ClientSize = New-Object System.Drawing.Size([int](520 * $scale), [int](236 * $scale))

$script:mic = $null
$script:loading = $false
$script:balancing = $false
$script:note = ''
$sliders = @()
$values = @()
$rows = @(
    @{ Name = 'Blue mic'; Color = [System.Drawing.Color]::FromArgb(0, 90, 200) },
    @{ Name = 'Red mic'; Color = [System.Drawing.Color]::FromArgb(200, 30, 30) }
)

function Show-Value([int] $i, [double] $db) {
    $values[$i].Text = '{0:+0;-0;0} dB' -f [math]::Round($db)
}

function Update-Window {
    if ([Balance]::Running) { $status.Text = [Balance]::Message; return }
    if ($script:balancing) {
        $script:balancing = $false
        $script:note = [Balance]::Message
        $timer.Interval = 1000
    }
    try {
        if (-not $script:mic) { $script:mic = Find-Mic }
        if (-not $script:mic) { throw 'not connected' }
        $levels = [MicLevels]::Get($script:mic)
        if ($levels.Count -ne 2) { throw 'not two channels' }
        $script:loading = $true
        foreach ($i in 0, 1) {
            if (-not $sliders[$i].Capture) { # do not fight the mouse
                $sliders[$i].Value = [math]::Max($MinDb, [math]::Min($MaxDb, [int][math]::Round($levels[$i])))
                Show-Value $i $levels[$i]
            }
            $sliders[$i].Enabled = $true
        }
        $reset.Enabled = $true
        $auto.Enabled = $true
        $status.Text = if ($script:note) { $script:note } else {
            "Raise slowly. If it howls, turn it down.`nTo balance: hold both mics side by side near the speaker."
        }
    } catch {
        $script:mic = $null
        foreach ($i in 0, 1) { $sliders[$i].Enabled = $false; $values[$i].Text = '-' }
        $reset.Enabled = $false
        $auto.Enabled = $false
        $status.Text = 'SingStar adapter not found. Plug it in.'
    } finally {
        $script:loading = $false
    }
}

function Start-Balance {
    $speaker = Find-Speaker
    if (-not $speaker) { $script:note = 'Open Karaoke Mic, choose your speaker and press Start once.'; Update-Window; return }
    foreach ($c in $sliders + $reset + $auto) { $c.Enabled = $false }
    $script:balancing = $true
    [Balance]::Start($script:mic, $speaker, $MinDb, $MaxDb)
    $timer.Interval = 200
}

function Set-Mic([int] $i, [int] $db) {
    $script:note = ''
    try { [MicLevels]::Set($script:mic, $i, $db); Show-Value $i $db } catch { Update-Window }
}

foreach ($i in 0, 1) {
    $y = 20 + 58 * $i
    $label = New-Object System.Windows.Forms.Label
    $label.Text = $rows[$i].Name
    $label.ForeColor = $rows[$i].Color
    $label.Font = New-Object System.Drawing.Font('Segoe UI', 10, [System.Drawing.FontStyle]::Bold)
    Set-Box $label 16 ($y + 4) 84 24

    $slider = New-Object System.Windows.Forms.TrackBar
    $slider.AutoSize = $false
    $slider.Minimum = $MinDb
    $slider.Maximum = $MaxDb
    $slider.TickFrequency = 5
    $slider.SmallChange = 1
    $slider.LargeChange = 3
    $slider.AccessibleName = $rows[$i].Name
    $slider.Tag = $i
    $slider.Enabled = $false
    Set-Box $slider 100 $y 336 44
    $slider.Add_ValueChanged({
        if (-not $script:loading) { Set-Mic ([int]$this.Tag) $this.Value }
    })

    $value = New-Object System.Windows.Forms.Label
    $value.TextAlign = 'MiddleRight'
    Set-Box $value 438 ($y + 2) 66 24

    $sliders += $slider
    $values += $value
    $form.Controls.AddRange(@($label, $slider, $value))
}

$status = New-Object System.Windows.Forms.Label
$status.ForeColor = [System.Drawing.Color]::FromArgb(90, 90, 90)
Set-Box $status 16 138 488 44

$reset = New-Object System.Windows.Forms.Button
$reset.Text = 'Both to 0 dB'
$reset.Enabled = $false
Set-Box $reset 374 186 130 36
$reset.Add_Click({ foreach ($i in 0, 1) { Set-Mic $i 0 }; Update-Window })

$auto = New-Object System.Windows.Forms.Button
$auto.Text = 'Balance automatically'
$auto.Enabled = $false
Set-Box $auto 16 186 190 36
$auto.Add_Click({ Start-Balance })
$form.Controls.AddRange(@($status, $auto, $reset))

# Follows changes made elsewhere, and the adapter being plugged in or out.
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 1000
$timer.Add_Tick({ Update-Window })
$form.Add_Shown({ Update-Window; [void]$sliders[0].Focus(); $timer.Start() })
# Closing in the middle would leave Karaoke Mic stopped.
$form.Add_FormClosing({ if ([Balance]::Running) { $_.Cancel = $true } })
[void]$form.ShowDialog()
$timer.Dispose()
