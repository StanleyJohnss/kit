# kit film

- `kit film render FILM [--out F.mp4] [--music F | --no-music] [--jobs N] [--verify] [--fps N] [--crf N]`: an H.264 MP4 of an HTML scene with its soundtrack; run `kit film check FILM --pure T,...` before `--jobs` draws contiguous frame slices side by side. Automatically runs a fast PSNR glitch check at the end (exit 1 if a frame glitches); `--verify` renders twice and compares every frame via PSNR.
- `kit film render`, `stills`, `check` and `sound` take `--param K=V`, `--no-captions`, `--scale N`, and `--seek EXPR`, `--stage CSS` and `--duration EXPR` for a scene without kit's conventions.
- `kit film stills FILM --at T,... | --every S [--sheet]`: frames of the scene without rendering the video.
- `kit film sound FILM [--out F.m4a | --measure] [--music F | --no-music]`: the soundtrack alone, or its loudness and true peak.
- `kit film look MP4|URL --at T,... | --every S [--crop X,Y,W,H] [--zoom F] [--sheet]`: frames of a video file or URL, instead of ffmpeg frame extraction.
- `kit film music FILE... [--near S]`: a track's tempo, drop and beat offset.
- `kit film probe MP4 [--sources PATH,...]`: size, fps, codecs, loudness, black and frozen spans, and whether a source is newer.
- `kit film verify VIDEO [OTHER]`: read-only PSNR check — with one file flags single-frame glitches (`psnr(n, n+1) < 45 dB` while `psnr(n, n+2) >= 50 dB`); with two files compares them frame by frame (exit 1 on any frame under 45 dB or differing lengths).
- `kit film web MP4|FRAMES --profile 16x9|9x16|clip | --size WxH [--crf N] [--max-kb KB] [--fps N] [--bg COLOR] [--loop] [--poster T [--poster-out F]]`: an encode for a site, or an MP4 of PNG or JPEG frames.
- FILM is the film's directory (with `scene.html` and `film.json`), a scene's HTML file, or the URL of a page that draws frames, such as a dev server's route. The scene draws the frame at `t` seconds in `window.renderFrame(t)` as a pure function of time (it may return a promise), inside `#stage`, and may set `window.assetsReady` and `window.CUES` (`{ sfx, t, gain }` for the sound effects `sfx.json` names).
- `film.json`: `width`, `height`, `duration`, `fps` (30), `scale` (1) and `music` (`file`, `trackDrop`, `drop`, `fadeOut`, `gain`, `limit`); it reaches the scene as `window.FILM`. `--param K=V` sets a dotted path (`music.bpm=148`, JSON when it parses), so a scene without film.json gets `--param width=1920 --param height=1080 --param duration=30`.
- A page with its own contract: `--seek 'window.x.seek(t * 1000)'` draws the frame, `--stage CSS` names the element captured, `--duration 'window.x.duration / 1000'` gives the length.
- `render` writes `film/NAME.mp4` in kit's output directory, or `--out F.mp4`; `--crf` 0 to 51 (18), `--fps`, `--jobs N` (1 to 32). `stills` writes `still-T.png`, at most 200 per call; `--sheet` adds `sheet.png`. `sound --measure` prints loudness and true peak without saving. `check --pure T,...` draws frames at T, others, then T again and exits 1 if the two differ.
- `look`: `--at 1.5,8` or `--every 2`, `--crop X,Y,W,H` in the video's pixels, `--zoom 4` after the crop, `--sheet` for one labelled sheet; a URL is read by ffmpeg with range requests and `--timeout S` bounds the wait for data. Frames go to `film/NAME/` in kit's output directory, or `--out DIR`.
- `web`: `--profile` 16x9 (1920×1080, crf 26), 9x16 (1080×1920, crf 24) or clip (720×1280); `--size WxH` any even size up to 4096 (accepts 1 px even-rounding when exact aspect is odd, with `setsar=1`); `--poster T` saves a JPEG at T seconds next to the MP4. `--max-kb KB` keeps the best crf that fits, exit 1 with the smallest size when none does (Telegram: 2048). FRAMES is a folder of PNG or of JPEG frames (name order, numbers counted; the kind with more files plays) or a pattern such as `frames/%04d.png` or `shots/%06d.jpg` from any start number, read with no conversion; a gap exits 2; `--fps` (30); transparent PNG frames need `--bg COLOR` or exit 2 (JPEG has no alpha); `--loop` exits 1 when the last frame repeats the first (name given) or the last-to-first step is over twice the median. `probe --sources PATH,...` exits 1 when a source changed after the video; it also flags black and frozen spans and loudness.
- `music FILE... --near S` measures the drop candidate nearest second S rather than the strongest.

Invocations:

- `kit film stills films/demo --at 0,2.5,6 --sheet`: look at the scene before rendering.
- `kit film check films/demo --pure 1,4` and then `kit film render films/demo --jobs 4 --verify`
- `kit film render films/demo --no-music --out runtime/demo.mp4`
- `kit film verify runtime/demo.mp4` or `kit film verify take1.mp4 take2.mp4`
- `kit film look runtime/demo.mp4 --at 3.2 --crop 0,0,640,360 --zoom 3`: instead of `ffmpeg -ss 3.2 -frames:v 1`.
- `kit film look https://example.com/demo.mp4 --every 5 --sheet`
- `kit film probe runtime/demo.mp4 --sources films/demo`
- `kit film web runtime/demo.mp4 --profile 16x9 --poster 1`
- `kit film web frames/%04d.png --size 800x800 --fps 24 --max-kb 2048 --loop --bg '#121314'`: a loop of frames for a 2 MB profile video, instead of loop.py and seam.py.

Mistakes:

- `ffmpeg -ss … -vframes 1` and `ffprobe` by hand to inspect a video: use `look` and `probe`; the sheet shows many frames in one read.
- Rendering a long film to check a detail: `stills --at T` draws one frame in seconds.
- `--jobs` on a scene that keeps state between frames renders differently; `check --pure` first.
- An odd width or height, or a `#stage` that is not the film's size, exits 2.
- Hand-built Playwright plus ffmpeg pipelines for HTML scenes; the contract above is the whole interface.
