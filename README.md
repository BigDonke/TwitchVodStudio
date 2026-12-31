# TwitchVodStudio

TwitchVodStudio is a Windows app for downloading Twitch VODs and clips along with the chat. You can show the chat next to the stream or over it.

![TwitchVodStudio window](docs/app.png)

## Features

- Download VODs, highlights and clips in the quality you pick.
- Trim a VOD and download only the part you want.
- Open a channel and queue as many of its videos or clips as you like.
- Show the chat next to the stream, or over it in a box you can move, resize and make see-through.
- Keep the emotes, including the ones from 7TV, BetterTTV and FrankerFaceZ.
- Hide bots and anyone else you don't want in the chat.
- Save the chat on its own, as a video or as JSON.
- Encode on an NVIDIA, Intel or AMD GPU or on the CPU, in H.264, HEVC or AV1. Downloads without the chat aren't re-encoded.
- Save videos as MP4, MKV or MOV.

| Chat over the stream | Chat next to the stream |
| --- | --- |
| ![Chat over the stream](docs/chat-in-picture.jpg) | ![Chat next to the stream](docs/chat-beside.jpg) |

## Download

Download `TwitchVodStudio.exe` from [Releases](../../releases) and run it. You need 64-bit Windows 10 or 11. ffmpeg is already in the exe.

The exe isn't signed, so Windows SmartScreen may warn you the first time. Click More info, then Run anyway.

## How to use

1. Paste a link or type a channel name, then press Load.
2. Pick the quality, what you want to save and where.
3. Press Add to queue. The download starts on its own.

## Building

You need stable Rust.

```
cargo build --release -p twitch-vod-studio
```

The exe ends up in `target/release` and uses the ffmpeg on your PATH. If you want ffmpeg inside the exe, like in the releases, run `vendor/ffmpeg/build.sh` in the MSYS2 UCRT64 shell before building.

## Background

TwitchVodStudio started as a set of PowerShell and Python scripts I used to download VODs and put the chat into them. I built the app with the help of AI, mainly Claude Code.

## Credits

- [TwitchNoSub](https://github.com/besuper/TwitchNoSub) by besuper. The VOD playlist logic is ported from it (Apache-2.0).
- [TwitchDownloader](https://github.com/lay295/TwitchDownloader) by lay295. I used it as the reference for the Twitch API queries (MIT).
- [FFmpeg](https://ffmpeg.org), x264, x265, SVT-AV1 and the other libraries in the built-in ffmpeg.
- [egui](https://github.com/emilk/egui) and the other Rust crates.
- Emotes from [7TV](https://7tv.app), [BetterTTV](https://betterttv.com) and [FrankerFaceZ](https://www.frankerfacez.com).

[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists everything with its license.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).

TwitchVodStudio isn't affiliated with Twitch.
