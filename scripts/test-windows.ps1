param(
    [string]$BinDir,
    [ValidateSet('h264', 'hevc', 'av1')]
    [string]$Codec = 'h264',
    [ValidateSet('h264', 'hevc', 'av1')]
    [string]$CheckUnavailableCodec,
    [switch]$CheckConflict,
    [switch]$CheckManager,
    [ValidateRange(0,86400)]
    [int]$SoakSeconds = 0,
    [switch]$CheckRecovery,
    [switch]$CheckMonitors,
    [switch]$CheckScreenshot
)
$ErrorActionPreference = 'Stop'
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)
if (!$BinDir) {
    $BinDir = if (Test-Path -LiteralPath "$PSScriptRoot\chroma-service.exe") { $PSScriptRoot } else { "$PSScriptRoot\..\target\release" }
}
$BinDir = (Resolve-Path -LiteralPath $BinDir).Path
$ctl = Join-Path $BinDir 'chroma-ctl.exe'
$service = Join-Path $BinDir 'chroma-service.exe'
if (!(Test-Path -LiteralPath $ctl) -or !(Test-Path -LiteralPath $service)) {
    throw 'Build Chroma first or pass -BinDir with the path to the unpacked Windows build.'
}
if ((Get-Process -Id $PID).SessionId -eq 0) {
    throw 'Run this check in the signed-in Windows desktop session.'
}
if (Get-Process -Name chroma-service -ErrorAction SilentlyContinue) {
    throw 'A recorder is already active. Exit it from its tray menu before running this test.'
}
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CaptureCheck {
    [DllImport("user32.dll")] public static extern bool PostThreadMessage(uint thread, uint message, UIntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool RegisterHotKey(IntPtr h, int id, uint mods, uint key);
    [DllImport("user32.dll")] public static extern bool UnregisterHotKey(IntPtr h, int id);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr window, uint msg, IntPtr w, IntPtr l);
    public static IntPtr ManagerWindow(uint pid) {
        return OwnedWindow(pid, null, "Chroma");
    }
    public static IntPtr OwnedWindow(uint pid, string cls, string title) {
        // MainWindowHandle excludes windows started with a hidden show state.
        if (String.IsNullOrEmpty(cls)) cls = null;
        if (String.IsNullOrEmpty(title)) title = null;
        IntPtr h = IntPtr.Zero;
        while ((h = FindWindowEx(IntPtr.Zero, h, cls, title)) != IntPtr.Zero) {
            uint owner;
            GetWindowThreadProcessId(h, out owner);
            if (owner == pid) return h;
        }
        return IntPtr.Zero;
    }
    [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr h, int how);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(long pt);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr mode);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
}
'@
function Get-CaptureStatus {
    # PowerShell 5 treats native stderr as a terminating error with Stop.
    $line = & { $ErrorActionPreference = 'Continue'; & $ctl status 2>$null }
    if ($LASTEXITCODE -ne 0) { return }
    $response = $line | ConvertFrom-Json
    if ($response.Error) { throw $response.Error }
    if ($response.Status.error) {
        Get-Content -LiteralPath "$profile\recorder.log" -Tail 18 | Write-Warning
        throw $response.Status.error
    }
    $response.Status
}

function Test-WindowPixels {
    $fixture.Refresh()
    Add-Type -AssemblyName System.Windows.Forms
    $dpi = [CaptureCheck]::SetThreadDpiAwarenessContext([IntPtr](-4))
    try {
        $screen = [System.Windows.Forms.Screen]::AllScreens | Sort-Object Primary | Select-Object -First 1
        $null = [CaptureCheck]::SetWindowPos($fixture.MainWindowHandle, [IntPtr](-1),
            $screen.Bounds.Left + 60, $screen.Bounds.Top + 60, 640, 360, 0x50)
        Start-Sleep -Milliseconds 300
        $area = New-Object CaptureCheck+Rect
        if (![CaptureCheck]::GetWindowRect($fixture.MainWindowHandle, [ref]$area)) {
            throw 'Cannot locate the test window.'
        }
        $pixelX = [int](($area.Left + $area.Right)/2)
        $pixelY = [int]($area.Top + ($area.Bottom - $area.Top)*0.88)
        $point = ([long]$pixelY -shl 32) -bor ([long]$pixelX -band 4294967295)
        if ([CaptureCheck]::WindowFromPoint($point) -ne $fixture.MainWindowHandle) {
            throw 'The sample is obscured. No desktop pixels were read.'
        }
    } finally { $null = [CaptureCheck]::SetThreadDpiAwarenessContext($dpi) }

    # Read the binary IPC stream in memory. No desktop image is written to disk.
    $client = New-Object System.Diagnostics.Process
    $client.StartInfo.FileName = $ctl
    $client.StartInfo.Arguments = 'frame'
    $client.StartInfo.UseShellExecute = $false
    $client.StartInfo.CreateNoWindow = $true
    $client.StartInfo.RedirectStandardOutput = $true
    try {
        $null = $client.Start()
        $reader = New-Object IO.BinaryReader($client.StandardOutput.BaseStream)
        $header = ''
        do {
            $byte = $reader.ReadByte()
            if ($byte -eq 10) { break }
            if ($header.Length -gt 4096) { throw 'Invalid frame header.' }
            $header += [char]$byte
        } while ($true)
        $frame = ($header | ConvertFrom-Json).Frame
        $x = $pixelX - $frame.origin[0]
        $y = $pixelY - $frame.origin[1]
        if ($x -lt 0 -or $x -ge $frame.width -or $y -lt 0 -or $y -ge $frame.height) {
            throw 'Test pixel outside the desktop.'
        }
        $offset = ($frame.width * $y + $x) * 4
        $stream = $reader.BaseStream
        $block = New-Object byte[] 65536
        while ($offset -gt 0) {
            $read = $stream.Read($block, 0, [Math]::Min([int]$offset, $block.Length))
            if (!$read) { throw 'Incomplete desktop frame.' }
            $offset -= $read
        }
        $pixel = $reader.ReadBytes(4)
        $stream.CopyTo([IO.Stream]::Null)
        $client.WaitForExit()
        if ($client.ExitCode -or $pixel[0] -ne 200 -or $pixel[1] -ne 144 -or $pixel[2] -ne 28) {
            throw "Sample window test expected BGR 200 144 28, received $($pixel[0..2])."
        }
        'Exact test-window pixel matched through the desktop screenshot API'
    } finally { $client.Dispose() }
}

function Wait-CaptureSource([bool]$window) {
    $until = [DateTime]::UtcNow.AddSeconds(25)
    do {
        Start-Sleep -Milliseconds 300
        if ($recorder.HasExited) { throw "Recorder exited with code $($recorder.ExitCode)." }
        $status = Get-CaptureStatus
        if ($status.recording) {
            if ($window -and $status.source -eq 'ChromaTestWindow.exe' -and $status.game -eq 'Window test' -and $status.fps -eq 30 -and $status.buffered_seconds -ge 2) {
                return $status
            }
            if (!$window -and $status.source -like 'Monitor *' -and $status.fps -eq $config.fps -and
                $status.height -eq $config.output_height -and $status.buffered_seconds -ge 1) {
                return $status
            }
        }
    } while ([DateTime]::UtcNow -lt $until)
    if (Test-Path -LiteralPath "$profile\recorder.log") { Get-Content -LiteralPath "$profile\recorder.log" -Tail 6 | Write-Warning }
    throw "Capture didn't switch or buffer in time. Window expected = $window."
}

$previousAppData = $env:APPDATA
$root = Join-Path ([IO.Path]::GetTempPath()) ('chroma-check-' + [guid]::NewGuid().ToString('N'))
$sample = Join-Path $root 'ChromaTestWindow.exe'
$profile = Join-Path $root 'Chroma'
$library = Join-Path $root 'library'
$fixture = $recorder = $manager = $null
$reserved = $false
try {
    $null = New-Item -ItemType Directory -Path $profile, $library
    $env:APPDATA = $root
    # A separate, uniquely named process exercises normal Windows game matching.
    $source = Join-Path $root 'TestWindow.cs'
    @'
using System;
using System.Drawing;
using System.Windows.Forms;
sealed class TestWindow : Form {
    readonly Timer clock = new Timer { Interval = 50 };
    int phase;
    protected override bool ShowWithoutActivation { get { return true; } }
    TestWindow() {
        Text = "Chroma capture test";
        FormBorderStyle = FormBorderStyle.None;
        StartPosition = FormStartPosition.Manual;
        Rectangle desktop = Screen.AllScreens[0].Bounds;
        Location = new Point(desktop.Left + 30, desktop.Top + 30);
        ClientSize = new Size(640, 360);
        BackColor = Color.FromArgb(28, 144, 200);
        DoubleBuffered = true;
        clock.Tick += (s,e) => { phase++; Invalidate(); if (phase > 20 * (100 + int.Parse(Environment.GetCommandLineArgs()[1]))) Close(); };
        clock.Start();
    }
    protected override void OnPaint(PaintEventArgs e) {
        e.Graphics.FillRectangle(Brushes.Gold, (phase * 8) % 600, 70, 40, 220);
        e.Graphics.DrawString("Chroma recording test", SystemFonts.MessageBoxFont, Brushes.White, 18, 20);
    }
    [STAThread] static void Main() { Application.Run(new TestWindow()); }
}
'@ | Set-Content -LiteralPath $source -Encoding Ascii
    & "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$sample" $source
    if ($LASTEXITCODE) { throw 'Could not compile the sample window.' }
    $config = @{
        clips_dir = $library; codec = $Codec.ToLowerInvariant(); fps = 20; replay_seconds = 5; output_height = 480
        capture_system_audio = $false; capture_mic = $false; voice_clip = $false
        notify_on_save = $false; auto_detect_games = $false
        games = @(@{ executable = 'ChromaTestWindow.exe'; title = 'Window test'
                    quality = @{ fps = 30; output_height = 720; bitrate_kbps = 3500 } })
    }
    if ($CheckConflict) {
        $reserved = [CaptureCheck]::RegisterHotKey([IntPtr]::Zero, 787, 6, 0x77)
        if (!$reserved) { throw 'Cannot reserve Ctrl+Shift+F8 for the shortcut conflict check.' }
        $config.hotkey = 'Ctrl+Shift+F8'
    }
    [IO.File]::WriteAllText("$profile\config.json", ($config | ConvertTo-Json -Depth 5))
    $fixture = Start-Process -FilePath $sample -ArgumentList "$SoakSeconds" -WindowStyle Hidden -PassThru
    $null = $fixture.WaitForInputIdle(5000)
    $fixture.Refresh()
    if ($fixture.MainWindowHandle -eq [IntPtr]::Zero) {
        $null = Add-Type -Namespace ChromaCheck -Name Windows -MemberDefinition '[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern System.IntPtr FindWindow(string cls, string title);'
        $handle = [ChromaCheck.Windows]::FindWindow($null, 'Chroma capture test')
        if (!$handle.ToInt64()) { throw 'Sample window was not created.' }
        $null = [CaptureCheck]::ShowWindowAsync($handle, 4)
    }
    $recorder = Start-Process -FilePath $service -WindowStyle Hidden -PassThru
    $status = Wait-CaptureSource $true
    $recorder.Refresh()
    "Window capture $($status.width)x$($status.height) at $($status.fps) fps, encoder=$($status.encoder.name), hardware=$($status.encoder.hardware), working set $([math]::Round($recorder.WorkingSet64 / 1MB)) MiB"
    $caps = (& $ctl capabilities | ConvertFrom-Json).Capabilities
    if (!$caps.replay -or $caps.screenshot_modes.Count -ne 3) { throw 'Missing Windows capture modes.' }
    $checks = ('"Diagnostics"' | & $ctl request | ConvertFrom-Json).Diagnostics
    $keys = $checks | Where-Object name -eq 'Keyboard shortcuts'
    if (!$keys) { throw 'Missing keyboard shortcut diagnostics.' }
    $keys.detail
    if ($CheckConflict -and ($keys.ok -or $keys.detail -notlike '*Ctrl+Shift+F8*')) { throw 'Shortcut conflict not reported.' }
    if (!$CheckConflict -and !$keys.ok) { throw 'One or more capture shortcuts were unavailable.' }
    if ($CheckConflict) {
        $active = ('"GetConfig"' | & $ctl request | ConvertFrom-Json).Config
        if ($active.clips_dir -ne $library -or $active.hotkey -ne $config.hotkey) { throw 'Wrong recorder profile.' }
        $invalid = $config.Clone()
        $invalid.hotkey = 'Ctrl+PrtSc'
        $rejected = @{SetConfig=$invalid} | ConvertTo-Json -Depth 6 -Compress | & $ctl request | ConvertFrom-Json
        if ($rejected.Error -notlike '*assigned more than once*') { throw 'Screenshot shortcut was not protected.' }
        if (![CaptureCheck]::UnregisterHotKey([IntPtr]::Zero, 787)) { throw 'Could not release the occupied shortcut.' }
        $reserved = $false
        $config.screenshot_hotkeys = @('Ctrl+Shift+F6', 'Ctrl+Shift+F7', 'Alt+PrintScreen')
        $saved = @{SetConfig=$config} | ConvertTo-Json -Depth 6 -Compress | & $ctl request | ConvertFrom-Json
        if ($saved -ne 'Ok') { throw 'Could not reapply the clip shortcut.' }
        $until = [DateTime]::UtcNow.AddSeconds(5)
        do {
            Start-Sleep -Milliseconds 150
            $keys = ('"Diagnostics"' | & $ctl request | ConvertFrom-Json).Diagnostics | Where-Object name -eq 'Keyboard shortcuts'
            if ($keys -and $keys.detail -notlike '*Ctrl+Shift+F8*') { break }
        } while ([DateTime]::UtcNow -lt $until)
        if (!$keys -or $keys.detail -like '*Ctrl+Shift+F8*') { throw 'Clip shortcut did not recover.' }
        $updated = ('"GetConfig"' | & $ctl request | ConvertFrom-Json).Config
        if (($updated.screenshot_hotkeys -join ',') -ne ($config.screenshot_hotkeys -join ',')) { throw 'Screenshot shortcuts did not update.' }
        if ([CaptureCheck]::RegisterHotKey([IntPtr]::Zero, 788, 6, 0x75)) {
            [void][CaptureCheck]::UnregisterHotKey([IntPtr]::Zero, 788)
            throw 'The new region shortcut was not registered.'
        }
        'Screenshot shortcut validation, live reassignment and clip shortcut recovery passed'
    }
    if ($CheckUnavailableCodec) {
        $attempt = $config.Clone()
        $attempt.codec = $CheckUnavailableCodec.ToLowerInvariant()
        $response = @{SetConfig=$attempt} | ConvertTo-Json -Depth 6 -Compress | & $ctl request | ConvertFrom-Json
        if ($response.Error -notlike '*hardware*encoder*') { throw "Expected $CheckUnavailableCodec to be rejected as unavailable." }
        $savedCodec = (Get-Content -Raw -LiteralPath "$profile\config.json" | ConvertFrom-Json).codec
        $live = Get-CaptureStatus
        if ($savedCodec -ne $Codec -or !$live.recording -or $live.buffered_seconds -lt 2 -or $live.encoder.name -ne $status.encoder.name) {
            throw 'Unsupported codec interrupted the recorder or overwrote the test profile.'
        }
        "Unsupported $CheckUnavailableCodec choice preserved $Codec recording and saved settings"
    }
    if ($SoakSeconds) {
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $nextSave = 60
        do {
            Start-Sleep -Seconds 5
            $recorder.Refresh()
            $live = Get-CaptureStatus
            if ($fixture.HasExited -or !$live.recording -or $live.source -ne 'ChromaTestWindow.exe' -or $live.buffered_seconds -lt 4) {
                throw 'Window recording stopped or the replay buffer drained during the soak test.'
            }
            $elapsed = [int]$watch.Elapsed.TotalSeconds
            if ($elapsed -ge $nextSave -and $elapsed + 5 -lt $SoakSeconds) {
                $checkpoint = (& $ctl clip | ConvertFrom-Json).ClipSaved
                if (!$checkpoint -or (Split-Path $checkpoint -Parent) -ne $library) { throw 'Checkpoint save failed.' }
                & ffmpeg.exe -v error -nostdin -xerror -i $checkpoint -map 0:v -f null -
                if ($LASTEXITCODE) { throw 'Checkpoint did not decode.' }
                $nextSave += 60
            }
            "Soak {0}s private={1:N1} MiB working={2:N1} MiB handles={3} buffered={4:N2}s" -f $elapsed, ($recorder.PrivateMemorySize64 / 1MB), ($recorder.WorkingSet64 / 1MB), $recorder.HandleCount, $live.buffered_seconds
        } while ($watch.Elapsed.TotalSeconds -lt $SoakSeconds)
    }
    if ($CheckRecovery) {
        $events = [CaptureCheck]::OwnedWindow($recorder.Id, 'ChromaRecorderEvents', $null)
        $scene = [CaptureCheck]::OwnedWindow($fixture.Id, $null, 'Chroma capture test')
        if (!$events.ToInt64() -or !$scene.ToInt64()) { throw 'Missing recorder or fixture window.' }
        # Only the test process receives these signals. Never change the actual display or power state.
        foreach ($change in @(
            @{message=0x7e; value=32; reason='display changed'; size=960},
            @{message=0x218; value=18; reason='system resumed'; size=640}
        )) {
            if (![CaptureCheck]::SetWindowPos($scene,[IntPtr]::Zero,0,0,$change.size,($change.size * 9 / 16),22)) {
                throw 'Could not resize the sample window.'
            }
            Start-Sleep -Milliseconds 500
            if (![CaptureCheck]::PostMessageW($events,$change.message,[IntPtr]$change.value,[IntPtr]::Zero)) {
                throw 'Could not post the recovery signal.'
            }
            $until = [DateTime]::UtcNow.AddSeconds(15)
            do {
                Start-Sleep -Milliseconds 150
                $found = Select-String -LiteralPath "$profile/recorder.log" -SimpleMatch "restarting capture: $($change.reason)" -Quiet
            } while (!$found -and [DateTime]::UtcNow -lt $until)
            if (!$found) { throw "Recovery did not run after $($change.reason)." }
            $fresh = Wait-CaptureSource $true
            if ($fresh.buffered_seconds -gt 4) { throw 'Resumed with pre-reset video in the buffer.' }
            "Recovered after $($change.reason) with $($fresh.buffered_seconds) seconds of fresh video"
        }
    }
    if ($CheckScreenshot) { Test-WindowPixels }
    if ($fixture.HasExited -or (Get-CaptureStatus).source -ne 'ChromaTestWindow.exe') { throw 'Sample is no longer selected.' }
    $save = & $ctl clip | ConvertFrom-Json
    if (!$save.ClipSaved) { throw "Clip save failed. $($save.Error)" }
    $file = Get-Item -LiteralPath $save.ClipSaved
    if ($file.DirectoryName -ne $library -or $file.Name -notlike 'Window test_*.mp4' -or !$file.Length) {
        throw 'Unexpected output path or empty MP4.'
    }
    "Saved sample MP4 ($($file.Length) bytes)"
    $nativeCheck = Join-Path $BinDir 'check-capture.exe'
    if (!(Test-Path -LiteralPath $nativeCheck)) {
        $nativeCheck = Join-Path $BinDir 'examples\check-capture.exe'
    }
    if (Test-Path -LiteralPath $nativeCheck -PathType Leaf) {
        & $nativeCheck $file.FullName $config.codec (Join-Path $root 'export.mp4')
        if ($LASTEXITCODE) { throw "Chroma could not verify the $Codec recording." }
    } elseif (!(Get-Command ffmpeg.exe -ErrorAction SilentlyContinue)) {
        throw 'Use the Windows check ZIP or build the check-capture example to verify the recording.'
    }
    if (Get-Command ffprobe.exe -ErrorAction SilentlyContinue) {
        # AV1 sequence limits can exceed the dimensions of every displayed frame.
        $meta = & ffprobe.exe -v error -select_streams v:0 -show_entries stream=codec_name:frame=width,height -of json $file.FullName | ConvertFrom-Json
        if ($LASTEXITCODE -or $meta.streams[0].codec_name -ne $Codec -or !$meta.frames.Count) {
            throw "Expected a decodable $Codec video stream."
        }
        foreach ($frame in $meta.frames) {
            if ($frame.width -ne $status.width -or $frame.height -ne $status.height) {
                throw "Expected $($status.width)x$($status.height), got $($frame.width)x$($frame.height)."
            }
        }
        "Verified $Codec and all $($meta.frames.Count) frame dimensions"
    }
    if (Get-Command ffmpeg.exe -ErrorAction SilentlyContinue) {
        $raw = Join-Path $root 'frames.rgb'
        & ffmpeg.exe -v error -nostdin -xerror -i $file.FullName -vf 'scale=32:18' -an -fps_mode passthrough -pix_fmt rgb24 -f rawvideo $raw
        if ($LASTEXITCODE) { throw 'MP4 did not decode.' }
        $pixels = [IO.File]::ReadAllBytes($raw)
        $frames = $pixels.Length / (32 * 18 * 3)
        if ($meta -and $frames -ne $meta.frames.Count) { throw 'Inconsistent number of decoded frames.' }
        if ($frames -lt 40) { throw "Too few decoded frames ($frames)." }
        $blue = 0
        $motion = 0
        for ($i=0; $i -lt $pixels.Length; $i+=3) {
            if ($pixels[$i] -lt 65 -and $pixels[$i+1] -gt 100 -and $pixels[$i+2] -gt 145) { $blue++ }
            if ($i -ge 1728 -and [math]::Abs([int]$pixels[$i] - $pixels[$i-1728]) -gt 50) { $motion++ }
        }
        if ($blue -lt $frames * 150 -or $motion -lt 50) { throw 'Unexpected pixels or no movement in the recorded test pattern.' }
        "Decoded $frames frames with expected colors and motion"
    }
    if ($CheckManager) {
        $manager = Start-Process -FilePath (Join-Path $BinDir 'chroma.exe') -WindowStyle Hidden -PassThru
        $until = [DateTime]::UtcNow.AddSeconds(12)
        do {
            Start-Sleep -Milliseconds 250
            if ($manager.HasExited) { throw "Manager exited with code $($manager.ExitCode)." }
            $handle = [CaptureCheck]::ManagerWindow($manager.Id)
        } while ($handle -eq [IntPtr]::Zero -and [DateTime]::UtcNow -lt $until)
        if ($handle -eq [IntPtr]::Zero) { throw 'Manager did not create its window.' }
        Start-Sleep -Milliseconds 1000
        if ([CaptureCheck]::ManagerWindow($manager.Id) -ne $handle -or
            ![CaptureCheck]::PostMessageW($handle, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) -or
            !$manager.WaitForExit(8000) -or $manager.ExitCode -ne 0) {
            throw 'Manager did not close cleanly.'
        }
        if ($recorder.HasExited -or !(Get-CaptureStatus).recording) { throw 'Closing the manager interrupted recording.' }
        'Manager launched, responded and closed independently of the recorder'
    }
    $null = $fixture.CloseMainWindow()
    if (!$fixture.WaitForExit(4000)) { throw 'Test window did not close.' }
    $monitor = Wait-CaptureSource $false
    "Monitor capture resumed at $($monitor.width)x$($monitor.height), $($monitor.fps) fps with $($monitor.buffered_seconds) seconds buffered"
    if ($CheckMonitors) {
        $names = ('"ListMonitors"' | & $ctl request | ConvertFrom-Json).Monitors
        if (!$names.Count) { throw 'No monitors were enumerated.' }
        for ($i=0; $i -lt $names.Count; $i++) {
            $config.monitor = $i
            $reply = @{SetConfig=$config} | ConvertTo-Json -Depth 6 -Compress | & $ctl request | ConvertFrom-Json
            if ($reply -ne 'Ok') { throw 'Monitor selection failed.' }
            $current = Wait-CaptureSource $false
            if ($current.source -ne "Monitor $($i+1)") { throw 'Wrong monitor selected.' }
            Start-Sleep -Milliseconds 700
            $later = Get-CaptureStatus
            if ($later.source -ne $current.source -or $later.buffered_seconds -le $current.buffered_seconds) { throw 'Monitor capture stalled.' }
            "Verified $($names[$i]) and growing replay buffer"
        }
    }
} finally {
    if ($manager -and !$manager.HasExited) { $manager.Kill(); $manager.WaitForExit() }
    if ($recorder -and !$recorder.HasExited) {
        $recorder.Refresh()
        $thread = $recorder.Threads | Sort-Object StartTime | Select-Object -First 1
        if ($thread) { $null = [CaptureCheck]::PostThreadMessage($thread.Id, 0x12, [UIntPtr]::Zero, [IntPtr]::Zero) }
        if (!$recorder.WaitForExit(5000)) { $recorder.Kill(); $recorder.WaitForExit() }
    }
    if ($fixture -and !$fixture.HasExited) { $fixture.Kill(); $fixture.WaitForExit() }
    if ($reserved) { $null = [CaptureCheck]::UnregisterHotKey([IntPtr]::Zero, 787) }
    $env:APPDATA = $previousAppData
    $expected = [IO.Path]::GetFullPath($root)
    if ((Test-Path -LiteralPath $root) -and (Resolve-Path -LiteralPath $root).Path -eq $expected -and
        (Split-Path $expected -Parent) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and
        (Split-Path $expected -Leaf) -match '^chroma-check-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $expected -Recurse -Force
    }
}
