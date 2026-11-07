# kit film

- `kit film render FILM [--out F.mp4] [--music F | --no-music] [--jobs N] [--fps N] [--crf N]`: an H.264 MP4 of an HTML scene with its soundtrack; run `kit film check FILM --pure T,...` before `--jobs` draws frames side by side.
- `kit film render`, `stills`, `check` and `sound` take `--param K=V`, `--no-captions`, `--scale N`, and `--seek EXPR`, `--stage CSS` and `--duration EXPR` for a scene without kit's conventions.
- `kit film stills FILM --at T,... | --every S [--sheet]`: frames of the scene without rendering the video.
- `kit film sound FILM [--out F.m4a | --measure] [--music F | --no-music]`: the soundtrack alone, or its loudness and true peak.
- `kit film look MP4|URL --at T,... | --every S [--crop X,Y,W,H] [--zoom F] [--sheet]`: frames of a video file or URL, instead of ffmpeg frame extraction.
- `kit film music FILE... [--near S]`: a track's tempo, drop and beat offset.
- `kit film probe MP4 [--sources PATH,...]`: size, fps, codecs, loudness, black and frozen spans, and whether a source is newer.
- `kit film web MP4 --profile 16x9|9x16|clip | --size WxH [--crf N] [--poster T [--poster-out F]]`: an encode for a site.
