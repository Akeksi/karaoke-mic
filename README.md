# Karaoke Mic

Plays a microphone through a TV, soundbar or speakers connected to a Windows PC, with as little delay as Windows allows. Music keeps playing normally from your browser or karaoke program on the same output. No virtual cable or driver is needed.

**[Download karaoke-mic.exe](https://github.com/Akeksi/karaoke-mic/releases/latest/download/karaoke-mic.exe)** (Windows 10 or 11, 64-bit, nothing to install)

Windows may show a blue "Windows protected your PC" box because the program is not signed. Choose **More info**, then **Run anyway**.

## Use

1. Turn on the TV and soundbar. Check that music from the PC plays through them.
2. Plug in the microphone and open `karaoke-mic.exe`.
3. Choose the microphone and the TV, then press **Start**.
4. Raise the volume slowly. If it starts to howl, turn it down and move the microphone away from the soundbar.
5. Press **Measure delay** and hold the microphone near the soundbar. You will hear seven chirps. The result is the real delay of your voice, with the TV and soundbar included.

Close Windows' own "Listen to this device" if you turned it on earlier. Otherwise you hear the voice twice.

## What the result means

| Total delay | Singing |
|---|---|
| under 30 ms | very good |
| 30-50 ms | usable, a slight echo |
| 50-80 ms | clearly late |
| over 80 ms | hard to sing with |

The app also estimates how much of the delay comes from the PC. That is typically 10-35 ms, depending on the microphone and HDMI drivers. The rest is the TV and soundbar, and no PC program can remove it.

Only the delay of the voice matters. You sing along with the music as you hear it, so delaying the music does not help.

## If the delay is too long

Change one thing at a time and measure again.

1. **TV:** turn on Game Mode for the PC's HDMI input. Set digital sound output to **PCM**, not Dolby or Auto. Set any audio delay or lip-sync setting to 0.
2. **Soundbar:** turn off surround, virtual, night and voice-enhancement modes. Try Game, Standard or Direct mode. Set its audio sync delay to 0.
3. **Cable between TV and soundbar:** if it is Bluetooth, change it to HDMI ARC/eARC or optical. Bluetooth alone is usually too slow.
4. **Skip the TV:** if the soundbar has an HDMI input, connect the PC to the soundbar and the soundbar to the TV. If it has an AUX input, try a cable from the PC's headphone jack and choose that output for both music and microphone.
5. **Microphone:** use a wired USB microphone or a USB receiver. Bluetooth microphones and headsets are too slow.

If it is still too late, use a microphone with a small mixer or active speaker of its own. The voice then does not pass through the PC or TV at all.

## Problems

- **Windows blocks the microphone:** Settings > Privacy & security > Microphone > allow desktop apps.
- **Another program needs the microphone too**, for example for scoring: untick *Fastest microphone mode*.
- **No sound:** the TV and music must use the same output, and the volume must be above "off".
- **Dropouts keep rising:** close heavy programs. The app adds a millisecond of buffer after each one until the sound is steady.

## Build

```
cargo test
cargo build --release
```

`cargo run --example probe` lists the devices. With `MIC OUT SECONDS` it runs the audio path muted and prints its state.

The app makes no network connections and records nothing to disk. Its settings are in `%APPDATA%\karaoke-mic`.
