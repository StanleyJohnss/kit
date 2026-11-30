# kit film — video from an HTML scene

FILM is the film's directory (with `scene.html`), a scene's HTML file, or the `http://` or
`https://` URL of a page that draws frames, such as a dev server's route. The scene contract
of the four project renderers stays the default:

- `window.renderFrame(t)` draws the frame at `t` seconds as a pure function of time, and may
  return a promise; `window.assetsReady` is a promise kit awaits, once for a file scene and for
  a URL on each pass of its wait, so a route that sets it only after its stage and
  `renderFrame` exist may not be waited on; the frame is the box of `#stage`, which for
  `render` must sit on whole pixels and have the film's size;
- `film.json` next to the scene sets `width`, `height`, `duration`, `fps` (30 by default) and
  `scale` (1), and reaches the scene as `window.FILM` before its own scripts run;
- `window.CUES`, read once the assets are ready, lists the sound effects as
  `{ sfx, t, gain = 0.5 }`: the effect `sfx.json` names `sfx` peaks at film time `t`; a cue
  earlier than the effect's `peak` starts it at 0, so it peaks at `peak`. A negative `t` or
  `gain` exits with 2. kit takes the first `sfx.json` in the film's directory or above it, up
  to its repository, or outside a repository up to the film's parent directory. An entry
  `{ url | file, peak }` is a URL fetched once into `$XDG_CACHE_HOME/kit/sfx/` (`~/.cache/kit`)
  or a file next to sfx.json, and `peak` is the second of its peak. A download over 20 MB, or
  with no audio ffmpeg can decode, such as an HTML page served with 200, an image or a silent
  video, is an error that names the effect and is not cached. Ctrl-C, SIGTERM and SIGHUP stop
  the downloads and the mix too;
- film.json's `music` sets the cut: `file` (relative to the film's directory, else, in a git
  repository, to the project root, the nearest `kit.toml` git does not ignore, else to the
  repository root),
  `trackDrop`, the second of the drop in the audio file, which `kit film music` measures, and
  `drop`, the film's second it lands on, `fadeOut` (1.5 s), `gain` (1), `loudness`, `limit`
  (0.84) and `leadLowpass` (Hz).

`FILM` is film.json with the flags applied: `--no-captions` sets `FILM.captions = false`,
`--param KEY=VALUE` sets a dotted path such as `music.bpm=148` (the value is JSON when it parses,
else text), `--fps` sets `FILM.fps`. A scene without film.json gets its size and length from
`--param width=1920 --param height=1080 --param duration=30`. `--scale` draws at that device
pixel ratio. A missing scene, a film.json that is not an object, a film with only one of width
and height, and a film without a duration exit with 2.

Three flags fit a page with a contract of its own, such as folio's dev route
`/render/<id>/`; they work for files too:

- `--seek EXPR` draws the frame: a JavaScript expression with `t` in seconds that may give a
  promise, by default `window.renderFrame(t)`; folio's is
  `window.__octavoRender.seek(t * 1000)`;
- `--stage CSS` names the element each frame captures, by default `#stage`;
- `--duration EXPR` gives the length in seconds once the page has loaded, such as
  `window.__octavoRender.duration / 1000`, instead of film.json's or `--param`'s.

Within `--timeout` after the load kit waits for `assetsReady`, the stage with a size,
`window.renderFrame` when `--seek` is not given, and `--duration`'s finite number over 0. A
URL's page is asked again every 50 ms until all are there, each pass awaiting the
`assetsReady` there is then, so a route that builds its stage after it loads works; a file scene
fails at once on what is missing. Past the timeout kit exits with 1 and names what was missing.
Without width and height from film.json or `--param`, the page loads at 1920x1080, the film
takes the size of the stage's box, the view takes that size, and the stage must keep it and lie
inside the view (exit 2 otherwise). `render` measures the size and length in one tab first, so
it checks them and opens at most a tab per frame; the other commands measure in their one tab.
A URL has no film.json, so `FILM` holds the flags alone and the music comes from `--music` or
`--param music.file=…`; its NAME is the words of the URL's path, such as `render-abc` for
`/render/abc/`, with a hash of the query and the fragment when it has either
(`render-abc-1f2e3d4c`), and the music and sfx.json are looked up from the current directory.

**`kit film render FILM [--out F.mp4] [--fps N] [--crf 18] [--jobs N] [--verify] [--scale S] [--param K=V]
[--seek EXPR] [--stage CSS] [--duration EXPR] [--no-captions] [--music F | --no-music]`**
renders the film with its soundtrack:

```
$ kit film render ~/dev/polyshop/design/video/films/mac-demo --param duration=3
/tmp/kit/film/mac-demo.mp4 1920x1080 1.2 MB
```

- for each frame `i` of `round(duration × fps)` it runs `--seek` with `t = i / fps`, waits for
  fonts and images (including inside same-origin iframes) to load and decode, waits two native
  animation frames so Blink commits and the compositor finishes rasterizing all layers, and takes
  a JPEG q95 screenshot of the stage;
- the frames go through a pipe to `ffmpeg -f image2pipe -c:v mjpeg -i -` and libx264 with
  `-preset slow -crf 18 -pix_fmt yuv420p -profile:v high -fps_mode cfr -movflags +faststart`;
  `scale=out_color_matrix=bt709:out_range=tv,setparams=color_primaries=bt709:color_trc=bt709`
  with `-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709` turns the
  full-range BT.601 JPEG frames into the limited-range BT.709 video players assume for HD:
  ffmpeg 9 no longer converts the range by itself (6.1 did), and it takes the primaries and
  transfer from the frames rather than from the flags; with `--scale` other than 1, the scale
  is `scale=W:H:flags=lanczos:…` and also brings the video back to the film's size. There is
  no glob in `-i`, no `-vsync` and no `drawtext`;
- the video is written to a new hidden file `.kit-PID-N.tmp` next to `--out` and renamed over
  it when ffmpeg succeeds, keeping the old MP4's permissions, so a failed or interrupted render
  leaves the old MP4; the encoding ffmpeg runs in its own process group and is killed with it.
  The frames go to ffmpeg through an asynchronous pipe, so Ctrl-C, SIGTERM and SIGHUP stop the
  render also while ffmpeg is not reading, and after the last frame, while ffmpeg finishes; a
  signal while the soundtrack goes in stops the render when that stream copy ends. A kit killed
  with SIGKILL leaves the hidden file behind, since ffmpeg then sees the end of its input and
  finishes it;
- the render takes a video slot after the tab that measures a size or length the page gives,
  and before its browser slots, and holds it until the soundtrack is in, since ffmpeg encodes
  on after the last frame; the frames' decoder, the filters and libx264 get the slot's threads.
  It waits for the video slot up to `--timeout` or 600 s, whichever is longer, since the render
  ahead may encode for minutes; `--timeout` (60 s by default) bounds the wait for the browser
  slots and the scene's load. A slot that stays busy exits with 1;
- the soundtrack, when the film has music or cues, is mixed before the first frame is drawn,
  so a bad cue, effect or music file fails at once, into a temporary M4A; after the frames one
  more ffmpeg run copies the video and the soundtrack into the MP4:
  - the music starts at `trackDrop − drop` in the file, so its drop lands on the film's, with
    silence before it when `trackDrop` is less than `drop`; it fades in over 0.04 s and out over
    `fadeOut`, and with `leadLowpass` it is low-passed until the drop;
  - each cue's effect starts at `t − peak` through `adelay`, at its `gain`;
  - `amix normalize=0` over silence of the film's length, then `loudnorm I=-14 TP=-1.5 LRA=11`,
    or with `"loudness": "linear"` one gain measured first that brings the mix to -14 LUFS, so
    a quiet build stays quiet; then `alimiter` at `limit`, cut to the film's length;
  - AAC 192k at 48 kHz;
- `--music F` takes another audio file for the same cut, `--no-music` leaves the effects alone.
  A music file film.json names and nobody has fetched is a warning, and the film gets its
  effects only; a missing `--music` file, bad `music` values, a cue sfx.json does not name and
  cues without sfx.json exit with 2. Of the `music` values only `limit` is checked when no
  music plays, since the limiter finishes the effects too;
- `--jobs N` (1 to 32) draws the frames in N tabs of the film browser side by side, each a
  scene loaded on its own and taking a browser slot; N is at most the machine's slots and the
  film's frames. Each tab owns a contiguous slice of frames (`k * total / N .. (k + 1) * total / N`)
  rather than alternating frames with other tabs, so per-tab composited layer rasters never
  oscillate between neighbouring frames. Tab 0 streams straight to ffmpeg while tabs `1..N` spool
  their slices into immediately-unlinked temporary files beside `--out`, keeping memory bounded
  and leaving no files behind on crash. A scene still needs to pass `film check --pure` for tabs
  starting mid-film to match a one-tab render. The page errors of all tabs are printed once each;
- at the end of every render (still holding the video slot), kit runs a fast single-file ffmpeg
  `psnr` check comparing frame `n` against `n+1` and `n+2`: any frame `n+1` where
  `psnr(n, n+1) < 45 dB` while `psnr(n, n+2) >= 50 dB` is flagged as a single-frame glitch
  (videos shorter than 3 frames pass without a check). `--verify` also renders a second take in
  fresh tabs and compares every frame via ffmpeg `psnr`, flagging any frame under 45 dB. When
  either check finds problems, kit still commits `--out` (so `kit film look` can inspect the
  flagged times), lists the frames in warnings and exits with 1;
- the default output is `film/NAME.mp4` in kit's output directory, NAME being the film's
  directory, or `DIR-STEM` when FILM is an HTML file other than `scene.html`, STEM being its
  name without `.html`, so the scenes of one directory get files of their own, or a URL's path
  words; `--out` must end
  in `.mp4`, and the path is printed absolute. Every 300 frames kit prints the progress to stderr;
- missing ffmpeg exits with 3 before the browser starts; an odd width or height, and a stage
  whose box is not the film's width and height, exit with 2. The page's errors are printed as
  warnings after the file.

**`kit film stills FILM --at T1,T2… | --every S [--sheet] [--out DIR]`** takes the same scene
flags and saves PNG frames, `still-T.png` with T to two decimals, in `film/NAME/` of kit's
output directory or in `--out DIR`, NAME as for `render`; the paths are printed absolute.
`--every S` takes a frame every S seconds from 0 to the end, the end `--duration` reads from
the page when it is given. For folio's dev route:
`kit film stills http://localhost:3100/render/ID/ --seek 'window.__octavoRender.seek(t * 1000)'
--stage '[data-scene-stage]' --duration 'window.__octavoRender.duration / 1000' --at 0,1 --sheet`.
`--sheet` also lays them out on `sheet.png`, each under its time, through `kit img sheet`'s
code, scaled to at most 480 pixels wide. A call takes 200 stills at most, and two times that
give the same file name, such as 0.501 and 0.504, or 0 and -0, exit with 2. Stills do not
use the frame rate, so a film.json `fps` such as 29.97, which `render` refuses, does not stop
them. Two calls that write stills of one film at once, with different `--param` values,
need their own `--out`. This was the most
common run: 283 of 551 render runs in polyshop.

```
$ kit film stills ~/dev/polyshop/design/video/films/mac-demo --at 1,4.5,10 --sheet
/tmp/kit/film/mac-demo/still-1.00.png 1920x1080 728 KB
/tmp/kit/film/mac-demo/still-4.50.png 1920x1080 476 KB
/tmp/kit/film/mac-demo/still-10.00.png 1920x1080 663 KB
/tmp/kit/film/mac-demo/sheet.png 1496x326 317 KB
```

**`kit film check FILM --pure T1,T2… [--out DIR]`** takes the same scene flags and checks that
the scene draws the frame at each T the same whatever it drew before, which `render --jobs`
relies on. In one tab it draws the times in order, then ten frames spread over the film, then
the times again backwards, and compares each pair of PNG drawings pixel by pixel. A pure frame
prints `T: pure`; one that changed prints the count of changed pixels, their box and both
drawings, saved as `pure-T-first.png` and `pure-T-again.png` in `film/NAME/` of kit's output
directory or in `--out DIR`, for `kit img diff`, and kit exits with 1. Times follow the rules
of `stills`; `--json` prints `frames` (`t`, `pure`, `differing`, `box`, `drawings`) and
`warnings`.

```
$ kit film check ~/dev/polyshop/design/video/films/mac-demo --pure 2,3.5
2.00s: 8520 pixels changed, box 778,19 1090x912: /Users/me/.claude/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-2.00-first.png /Users/me/.claude/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-2.00-again.png
3.50s: 256050 pixels changed, box 57,172 1797x891: /Users/me/.claude/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-3.50-first.png /Users/me/.claude/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-3.50-again.png
kit: 2 of 2 frames changed when drawn again
```

The next four commands take a finished MP4, the film's or any other, and need ffmpeg and
ffprobe (exit 3 without them). A missing file and one ffprobe exits with an error on exit
with 2; ffprobe failing to start or killed by a signal (SIGTERM, SIGINT, SIGHUP or another)
exits with 1. `look` also takes a URL, `probe`, `verify` and `web` read a local file and exit with
2 on a URL (`web` also reads frames, below). Like `render` and `sound`, they pass every file to ffmpeg as `file:PATH`, so a name
that starts with `-` or holds a colon stays a file name. The video's size is the picture's after the stream's rotation, as ffmpeg
decodes it, so a phone's portrait video is 1080x1920. Its length is the video stream's, up to
the end of its last frame, even when the sound runs longer. Interrupted by Ctrl-C, SIGTERM or
SIGHUP, kit kills ffmpeg's process group, removes its temporary file and exits with 128 plus
the signal. A signal ignored when kit started, under `nohup` or `trap '' HUP`, stays ignored,
and the encode goes on.

**`kit film look VIDEO --at T1,T2… | --every S [--crop X,Y,W,H] [--zoom F] [--sheet] [--timeout S] [--out DIR]`**
saves the frames at those times as `look-T.png` in `film/NAME/` of kit's output directory, NAME
being the file name without its extension, or in `--out DIR`. Each frame comes from its own
`ffmpeg -ss T -i VIDEO -frames:v 1` through a pipe, without a glob or `-vsync`; a time inside
the last frame's span gives that frame. `--crop` cuts a box in the video's pixels, `--zoom`
then scales by the factor with `kit img zoom`'s filters, and `--sheet` lays the frames out on
`look-sheet.png` like `stills --sheet`. Times follow the rules of `stills`; a time at or past
the end, a box outside the video and a frame over 16,384 pixels a side exit with 2.

VIDEO may be an `http://` or `https://` URL, in any case, passed to ffmpeg normalised: the
scheme and host lowercased, spaces and other such characters percent-encoded. With `-ss` before `-i`, ffmpeg fetches only the byte ranges it needs: a frame at
20 s of a 4K Apple Aerial `.mov` of several hundred MB took 11 s on box. NAME is then the
URL's last path segment without its extension and the query; a name of dots alone, or none,
is `video`. kit reads no packet list of a URL, which would fetch the whole video: its length
is the video stream's, or the container's when the stream has none, and its last frame starts
one frame before that. A container's length can run past the picture when the sound is
longer (WebM and MKV give no stream length): no frame there exits with 1, saying it is past
the end of the picture or giving ffmpeg's last error line.
ffmpeg gives up after `--timeout` seconds without the server's data (`-rw_timeout`; 60 by
default, 0.001 to 86400). ffmpeg takes its proxy only from `http_proxy`, for https too, and
only an `http://` one: when that variable is unset, kit sets it on ffmpeg from `HTTPS_PROXY`,
`ALL_PROXY` or their lowercase forms, and `no_proxy` from `NO_PROXY`, which ffmpeg follows
itself. Another proxy scheme exits with 3. Data that is no video ("Invalid data found" as
ffprobe's last line) and a 404 or 410 from the server exit with 2. Everything else exits with
1 and ffprobe's last line: other answers, a refused connection, a timeout and the proxy's own
refusals, such as a 407 or 403, or any code it answers to CONNECT, which ffprobe logs apart
from the server's answer.

```
$ kit film look /tmp/kit/film/mac-demo.mp4 --at 2 --crop 0,0,480,270 --zoom 2
/tmp/kit/film/mac-demo/look-2.00.png 960x540 97 KB
```

**`kit film probe MP4 [--sources PATH,…] [--timeout S]`** prints what a check of a finished
film needs:

```
$ kit film probe /tmp/kit/film/results.mp4
/tmp/kit/film/results.mp4 1080x1920 30 fps 3.00s h264 yuv420p 3.0 MB
audio: aac 48000 Hz 2 ch
loudness: -20.2 LUFS, range 20 LU, true peak -1.4 dBTP
black: none
frozen: none
```

- the size, frame rate, length, codec, pixel format and file size from ffprobe, and the first
  audio stream or `none`;
- one decoding pass of ffmpeg: `ebur128=peak=true` gives the integrated loudness, the
  loudness range and the true peak of the audio; `blackdetect=d=0.1:pix_th=0.1` the spans of
  black frames; `freezedetect=d=1` the spans where the picture stands still for a second or
  more. `tpad=stop=1:color=white` before them adds a white frame after the last, so a black or
  frozen span that runs to the end ends at the end of the last frame. The pass runs in a video
  slot with the decoder and the filters at the slot's threads, waiting for the slot up to
  `--timeout` seconds (600 by default) and exiting with 1 when it stays busy;
- a warning line when the video is full range (`yuvj420p` or `color_range=pc`), as
  `kit film render` wrote with ffmpeg 7 and later before #41: players that ignore the flag show
  crushed blacks and clipped whites, and `kit film web` re-encodes it in the limited range;
- `--sources` names the files and directories the video is made from. kit walks them,
  skipping hidden names, symlinked directories, dangling symlinks and the video itself, and
  prints `fresh` when every file is older than the video, or `stale` with the count and the
  newest file, and then exits with 1. A source that does not exist, and sources that hold no
  file, exit with 2.

Black and frozen spans, the loudness and the range warning are facts for the agent to judge,
since a fade from black or a held title card is often intended, so they do not change the exit
code.

**`kit film verify VIDEO [OTHER] [--timeout S]`** is a read-only PSNR check on finished local
video files (writes nothing to disk, runs in a video slot waiting up to `--timeout` seconds,
600 by default):

- with one file (`kit film verify VIDEO`), compares frame `n` against `n+1` and `n+2` via
  ffmpeg's `psnr` filter and flags any frame `n+1` where `psnr(n, n+1) < 45 dB` while
  `psnr(n, n+2) >= 50 dB` (catching unpainted-layer flashes and alternating-tab flicker; videos
  shorter than 3 frames pass cleanly). Prints frame indices, timestamps and dB values and exits 1
  when glitches are found. `--json` prints `{ mode: "single", path, frames, fps, ok, glitches }`;
- with two files (`kit film verify A.mp4 B.mp4`), compares the two renders frame by frame via
  ffmpeg's `psnr` filter, flagging any frame under 45 dB and any frame-count mismatch (exit 1);
  different dimensions exit 2 before decoding. `--json` prints
  `{ mode: "compare", path, other, frames, other_frames, compared, fps, min_psnr, ok, diffs }`
  (`min_psnr` and `skip_psnr` are `null` when identical/`inf`).

```
$ kit film verify /tmp/kit/film/demo.mp4
/tmp/kit/film/demo.mp4 450 frames ok
$ kit film verify /tmp/kit/film/take1.mp4 /tmp/kit/film/take2.mp4
/tmp/kit/film/take1.mp4 vs /tmp/kit/film/take2.mp4: 450 frames ok (min PSNR 61.4 dB)
```

**`kit film web MP4|FRAMES --profile 16x9|9x16|clip | --size WxH [--crf N] [--max-kb KB]
[--fps N] [--bg COLOR] [--loop] [--poster T [--poster-out F.jpg]] [--out F.mp4] [--timeout S]`**
encodes a video, or a sequence of PNG or JPEG frames, for a site or a profile, the step
`site-files.sh` repeats in Sundial and polyshop and loop.py in acme-mascot:

```
$ kit film web /tmp/kit/film/mac-demo.mp4 --size 1280x720 --poster 1.5 --poster-out site/hero-poster.jpg
/tmp/kit/film/mac-demo-1280x720.mp4 1280x720 313 KB
site/hero-poster.jpg 1280x720 87 KB
$ kit film web avatar/%04d.png --size 800x800 --fps 24 --max-kb 2048 --loop
/tmp/kit/film/avatar-800x800.mp4 800x800 1.5 MB  crf 25, 1.5 MB of --max-kb 2048; loop seam 1.1x the median step
```

- it takes exactly one of `--profile` and `--size`. The profiles are 16x9 at 1920×1080 and
  crf 26, 9x16 at 1080×1920 and crf 24, and clip at 720×1280 and crf 26; `--size WxH` gives
  any size with even sides up to 4096, such as Sundial's 1280x720, at crf 26; `--crf`
  overrides either;
- the video goes through `scale=W:H:flags=lanczos` with `render`'s conversion to
  limited-range BT.709, `setsar=1` (keeping square pixels) and its color flags, libx264
  `-preset slow -pix_fmt yuv420p -movflags +faststart` and AAC 128k, so a full-range or BT.601
  source comes out as limited-range BT.709. An untagged source is taken as BT.709 and only gets
  the tags. A BT.2020 or HDR (PQ, HLG) source is scaled with its own matrix, `setsar=1`, and tags
  and a warning, as kit does not tone-map;
- `--max-kb KB` keeps the best quality that fits in KB kilobytes (1024 bytes), for either
  input: it encodes at the crf (the profile's or `--crf`), then halves the range of crf values
  down to 16 when that fits, or up to 51 when it does not, as the size falls with the crf, so
  at most about six encodes. The result line names the crf and the size. When nothing fits,
  kit writes the smallest file it made and exits with 1, naming its size and crf. Telegram
  takes a profile video up to 2 MB, `--max-kb 2048`;
- FRAMES is a folder of PNG frames or of JPEG frames (`.jpg`, `.jpeg`), played in name order
  with the numbers counted (`frame2.png` before `frame10.png`; hidden files and other
  extensions are skipped; in a folder with both, the kind with more files plays and the
  others are skipped with a warning naming how many, which a later failure's message
  repeats; as many of each exits 2), or a printf
  pattern, a file name ending in `.png`, `.jpg` or `.jpeg` with one `%d` or `%0Nd`
  (`frames/%04d.png`, `frames/f%d.png`, `screencast/%06d.jpg`; `%4d` and a name with another
  extension exit 2) and any start number, 0 or 1 among them. ffmpeg reads JPEG frames as
  they are, with no conversion pass. A name holding `%d` or `%0Nd` that is no existing file is a pattern; a `%` in a
  folder name or in an MP4's name is a plain character. A number missing between the first and the last file in a pattern exits with 2
  naming the missing file. The frames play at `--fps` (30 by default, 1 to 240), and the
  default output is named after the folder, or the pattern's text before its number
  (the folder when there is none). The encode is the one above with no audio track. Frames of
  different sizes, a file that is not what its extension says (a JPEG named `.png`, a PNG
  named `.jpg`) and a path with a newline
  in it exit with 2 naming the file; the aspect ratio of
  the frames is checked against the profile or the size like a video's. `--fps`, `--bg` and
  `--loop` with an MP4 exit with 2, and `--loop` with fewer than two frames too;
- a PNG frame with a pixel that is not opaque (an alpha under 255) needs `--bg
  COLOR`, `#rrggbb`, `white` or `black` (an alpha in the colour is ignored): the frames
  are flattened onto it in the encode, since an MP4 carries no alpha. Without it kit exits
  with 2 naming the flag and the frame. kit reads the alpha from the PNG, palette
  transparency included, and opens only the frames that have an alpha channel unless
  `--loop` reads them all. JPEG has no alpha: `--bg` with JPEG frames does nothing and says
  so in the result's warnings. Without `--loop`, kit reads only a JPEG frame's SOF header (so
  lossless SOF3, 12-bit and over-512-MiB JPEGs that ffmpeg decodes directly are accepted); with
  `--loop`, kit decodes all frames in memory;
- `--loop` says the frames are a loop. kit takes the mean absolute RGB difference of
  consecutive frames (after flattening), the last to the first included, and exits with 1
  after writing the video when the last frame repeats the first (a difference under 0.01 of
  255), naming the frame to drop, or when the step from the last frame to the first is over
  twice the median step between the others. A loop of frames that never change from one to
  the next flags any seam. The result line gives the seam, `loop seam 1.1x the median step`.
  `--loop` needs two frames at least;
- `--poster T` also writes the frame at T seconds next to the MP4 with the extension `.jpg`,
  or to `--poster-out F`, through `-ss T -frames:v 1 -q:v 3` at the same size, like a frame of
  `look`; from frames, the source frame number `T × fps` (flattened onto `--bg`) is scaled,
  not a frame of the lossy MP4;
- a video whose aspect ratio does not match the profile's or the size's — exact, or within
  rounding one target side to the nearest even pixel (at most 1 px from the exact aspect value
  and at most 2% relative aspect change, so an odd half-height such as `2268x1474` downscales to
  `1134x738` or `1134x736` with `setsar=1`, while real aspect distortions are still refused) — an
  odd or malformed size, a poster time at or past the end, `--poster-out` without `--poster` or
  without `.jpg` or `.jpeg`, and an `--out` without `.mp4` exit with 2. So do, before the encode, an MP4 or
  poster path that is a directory, and a poster that is the input or the MP4 (through a
  symlink or a hard link, or where a write through the user's symlink would land). The MP4
  may be the input: both files are staged before the encode, which fails first when a
  directory cannot take them, and renamed into place after both are written. A smaller
  video is scaled up with a warning;
- the encode and the poster run in a video slot, the decoder, the filters and libx264 at the
  slot's threads; kit waits for the slot up to `--timeout` seconds (600 by default) and exits
  with 1 when it stays busy. Frames reach ffmpeg as a list on its standard input, so no
  temporary frames are written;
- the default output is `film/NAME-PROFILE.mp4` or `film/NAME-WxH.mp4` in kit's output
  directory. Each file is written to a new hidden file and renamed over it when ffmpeg
  succeeds and wrote something, as `kit img` writes: through the user's own symlink, keeping
  an existing file's permissions.

**`kit film sound FILM [--out F.m4a | --measure]`** takes the scene flags and `--music F |
--no-music`, opens the scene for its cues and mixes the soundtrack alone into `film/NAME.m4a` of
kit's output directory, NAME as for `render`. `--measure` mixes it to a temporary file and prints the loudness of what
the film would get, AAC encode included, which can push the true peak over the limiter's
ceiling. A film with no music and no cues exits with 2, and the message names film.json's music
file when it was not found.

```
$ kit film sound ~/dev/polyshop/design/video/films/results
/tmp/kit/film/results.m4a 12s 100 KB  music runtime/music/drake-idgaf.m4a not found: effects only
$ kit film sound ~/dev/polyshop/design/video/films/results --no-music --measure
-15.4 LUFS, true peak -1.4 dBTP, range 10.7 LU
```

**`kit film music AUDIO… [--near T]`** measures what film.json's `music` needs from an audio
file: the tempo (`bpm`), the second of the drop in the file (`trackDrop`) and `offset`, the
seconds from the drop to the drums' next beat when the slam is off their grid. It is the method
of polyshop's `runtime/music/analysis/pool_measure.py`, which started from a scout's guess of
the drop and the tempo; kit finds both itself. One line per file, then three more drop
candidates after `also`:

```
$ kit film music runtime/music/drake-21-savage-rich-flex.m4a runtime/music/travis-scott-dumbo.m4a
runtime/music/drake-21-savage-rich-flex.m4a bpm 153.2, drop 32.02 s (low +35.1 dB, mix +18.2 dB), offset 0.00 s; also 85.28 s (low +28.9 dB, mix +13.3 dB), 60.21 s (low +25.5 dB, mix +12.0 dB), 132.28 s (low +20.6 dB, mix +13.2 dB)
runtime/music/travis-scott-dumbo.m4a bpm 137, drop 13.74 s (low +45.1 dB, mix +15.3 dB), offset 0.22 s; also 176.00 s (low +16.6 dB, mix +6.7 dB), 225.05 s (low +12.3 dB, mix +6.1 dB), 77.68 s (low +11.1 dB, mix +2.7 dB)
```

- ffmpeg decodes the file to mono at 22,050 Hz. kit takes the power of the mix and of the band
  under 150 Hz (a 4th-order Butterworth run forwards and backwards) in 20 ms windows, and an
  onset curve: the rise of a log spectrum in 24 bands, a 23 ms window every 2.9 ms, whose
  peaks are the hits;
- the candidates: every 0.1 s from 1 s in, the 3 s after against the 3 s before, scored by the
  low band's jump (at most 40 dB) plus twice the mix's. The 3 s after must be within 9 dB of
  the track's loud level, and a mix 50 dB under it before is the file starting. The strongest
  is the drop; the others score 12 or more and lie 4 s apart;
- the slam: within 1 s of the candidate, the rise of the low band to within 6 dB of its level
  in the 2 s after, nearest the candidate, moved onto the strongest onset within 80 ms;
- the tempo: the grid from 88 to 176 BPM, at its best phase, that collects the most onset
  strength over up to 40 s after the slam, then a least-squares line through the onset peaks
  on its beats over 40 s and over up to 120 s. Both lines are kept when within 0.3 BPM of the
  grid's tempo, or 0.3 × 40 / S when the grid searched a span of S < 40 s (up to 3 BPM over
  4 s) and is coarser, so the tempo agrees with the grid of the drop and `offset`; a whole number when
  within 0.03 of one. The octave is fixed, so a track felt at 75 reads 150. Trap's kicks on dotted beats make
  the grid at 2/3 of the tempo nearly as strong as the real one, so of two tempos 3:2 apart the
  faster wins when it scores 75 % of the slower;
- the drop is the grid's beat when the slam is within 45 ms of one, and `offset` is 0.
  Otherwise the drop stays on the slam, lined up on the hits a whole number of beats after it,
  and `offset` is the time to the drums' next beat;
- `low` and `mix` are the power of the 2 s after the drop over the 2 s before;
- `--near T` measures the candidate nearest T instead of the strongest one, or, with none
  within 1 s of T, the low band's rise nearest T. A T past the end, a file ffmpeg exits with
  an error on, one under 8 s and a silent one exit with 2; ffmpeg failing to start, or
  stopped by a signal (killed by one such as SIGHUP, or exiting with 255 after SIGTERM or
  SIGINT, with no error logged or "received signal" last), exits with 1. With several files kit measures them all, prints the error of
  each one that fails on stderr (in the array with `--json`) and exits with the worst code;
- with under 5 s after the drop, or with hits on under 8 of the beats there (half of them when
  there are fewer than 16), the line says `no tempo`. A hit is an onset peak within 30 ms of
  the beat, at least a tenth as high as the 75th percentile of the onset peaks over those
  beats, so a slam far above the drums does not raise it, and above the flicker of a steady
  tone: a steady tone with one onset has one hit. The mix where a hit lies is at most 10 dB
  under its median over the beats: drums land on the music's level, while a pad of two tones
  a few Hz apart swells and fades, and its onset peaks lie in the nulls, 16 dB and more under
  it, so such a pad reads `no tempo`;
- `--json` prints an array: `path`, `duration`, `bpm` (null for `no tempo`), `drop`, `offset`,
  `low_db`, `mix_db` (both null for a drop in the first 0.25 s, `at the start` in the line) and
  `others`, each `{ drop, low_db, mix_db }`. A file that fails is `{ path, error }`;
- on the 31 tracks of polyshop's `pool.json` and `round2.json` (October 2026) every tempo
  came within 0.5 BPM of the record, and `--near` put 30 drops within 50 ms of it. The
  strongest candidate was the recorded drop in 22 tracks, and 7 more list it after `also`. A
  4-minute track takes about 1 s.

The film commands share a Chromium of their own started with the switches of `kit shot` plus
`--allow-file-access-from-files`, `--font-render-hinting=none`,
`--run-all-compositor-stages-before-draw`, `--disable-new-content-rendering-timeout` and
`--disable-checker-imaging`, so frames wait for full tile rasterization and image decode without
affecting the shared Chromium used by `shot`, `probe`, `site` and `render`. Every project renderer
(Sundial, polyshop, ratecard) passes the first, so a scene can read its sibling files; only
Sundial and polyshop pass the second, so ratecard's frames differ by a hair at glyph edges
from its own renderer's. In chrome-headless-shell on Linux a Sundial still matches render.mjs's
pixel for pixel; with system Chrome's new headless mode or on the Mac text may still be drawn
differently. `kit shot`, `kit probe` and `kit render` keep hinting, so `kit img diff` between a
film still and a shot of the same HTML shows differences at text edges.

Sources:

- `~/dev/Sundial/design/video/{render,soundtrack}.mjs` and `site-files.sh`;
- `~/dev/polyshop/design/video/*` and `runtime/music/analysis/pool_measure.py`;
- `~/dev/ratecard/design/video/render.mjs`;
- `~/dev/folio/scripts/render-scenes.mjs`.
