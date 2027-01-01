# Karaoke Mic

Plays a microphone through a TV, soundbar or speakers connected to a Windows PC, with as little delay as Windows allows. Music keeps playing normally from your browser or karaoke program on the same output. No virtual cable or driver is needed.

**[Download karaoke-mic.exe](https://github.com/Akeksi/karaoke-mic/releases/latest/download/karaoke-mic.exe)** (Windows 10 or 11, 64-bit, nothing to install)

Windows may show a blue "Windows protected your PC" box because the program is not signed. Choose **More info**, then **Run anyway**.

## Use

1. Turn on the TV and soundbar. Check that music from the PC plays through them.
2. Plug in the microphone and open `karaoke-mic.exe`.
3. Choose the microphone and the TV, then press **Start**.
4. Raise **Mic volume** slowly. If it starts to howl, turn it down and move the microphone away from the soundbar.
   **Total volume** is the Windows volume of the chosen output. It changes the music and the microphone together.
5. Press **Measure delay** and hold the microphone near the soundbar. You will hear seven chirps. The result is the real delay of your voice, with the TV and soundbar included.

Close Windows' own "Listen to this device" if you turned it on earlier. Otherwise you hear the voice twice.

**Treble** changes the voice, and also the music in fast mode. **Bass** changes only the music in fast mode. If the speaker sounds strained, lower the bass first.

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

## Fast mode

Many sound drivers only allow 10 ms blocks while programs share an output. In fast mode the app takes the output for itself and uses blocks of about 3 ms, if the driver allows it. Music then has to pass through the app:

1. In Windows, set the sound output to a **different** device than the one you listen to, such as a virtual cable or a muted TV.
2. In the app, choose your speakers as **TV / speakers**, and that other device under **Music from**.
3. Press **Start**. Music is heard only while the app is running, at half level to leave room for the voice.

The music is delayed slightly, which does not matter because you sing to what you hear. If the PC cannot keep up, the app lengthens the blocks by itself. If the output cannot be reserved, it uses the normal mode.

## Problems

- **Windows blocks the microphone:** Settings > Privacy & security > Microphone > allow desktop apps.
- **Another program needs the microphone too**, for example for scoring: untick *Fastest microphone mode*.
- **No sound:** the TV and music must use the same output, and **Mic volume** must be above "off" and **Total volume** above 0 %.
- **Dropouts keep rising:** close heavy programs. The app adds a millisecond of buffer after each one until the sound is steady.

## Build

```
cargo test
cargo build --release
```

`cargo run --example probe` lists the devices. With `MIC OUT SECONDS` it runs the audio path muted and prints its state.

The app makes no network connections and records nothing to disk. Its settings are in `%APPDATA%\karaoke-mic`.
