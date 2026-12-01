# TwitchVodStudio

Download Twitch VODs, clips and chat, and put the chat into the video. It is one Windows exe with nothing else to install.

![TwitchVodStudio window](docs/app.png)

## Features

- Download VODs, highlights and clips in the quality you pick, trimmed to the part you want.
- List all videos or clips of a channel and queue many at once.
- Save the chat as JSON or render it to a video, with Twitch, 7TV, BetterTTV and FrankerFaceZ emotes.
- Put the chat next to the stream or inside the picture, in one file. You set where the chat box sits, its size and how see-through it is.
- Hide users from the chat, for example bots.
- Encode on an NVIDIA, Intel or AMD GPU or on the CPU, in H.264, HEVC or AV1, saved as MP4, MKV or MOV.
- ffmpeg is built into the exe.

| Chat inside the picture | Chat next to the stream |
| --- | --- |
| ![Chat inside the picture](docs/chat-in-picture.jpg) | ![Chat next to the stream](docs/chat-beside.jpg) |

The chat in these images is made up.

## Download

Get `TwitchVodStudio.exe` from [Releases](../../releases) and run it. It needs 64-bit Windows 10 or 11.

The exe is not signed, so Windows SmartScreen may warn on the first start. Click More info, then Run anyway.

## How to use

1. Paste a VOD or clip link, or a channel name, and press Load.
2. Pick the quality, what to make and where to save it.
3. Press Add to queue.

## Building

You need Rust stable.

```
cargo build --release -p twitch-vod-studio
```

The exe lands in `target/release`. To build ffmpeg into it, run `vendor/ffmpeg/build.sh` in the MSYS2 UCRT64 shell first. Without that file the app uses ffmpeg from PATH.

## Credits

- [TwitchNoSub](https://github.com/besuper/TwitchNoSub) by besuper. The VOD playlist logic is ported from it (Apache-2.0).
- [TwitchDownloader](https://github.com/lay295/TwitchDownloader) by lay295, the reference for the Twitch API queries (MIT).
- [FFmpeg](https://ffmpeg.org), x264, x265, SVT-AV1 and the other libraries in the built-in ffmpeg.
- [egui](https://github.com/emilk/egui) and the other Rust crates.
- Emotes from [7TV](https://7tv.app), [BetterTTV](https://betterttv.com) and [FrankerFaceZ](https://www.frankerfacez.com).

[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists everything with its license.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE).

TwitchVodStudio is not affiliated with Twitch.
