# kit gallery — options to choose from

`kit gallery FILE|DIR... [--avatar] [--title TEXT] [--meta FILE] [--css FILE]... [--out PATH]` puts images (PNG, JPEG,
WebP, GIF, SVG), videos (MP4, M4V, WebM) and HTML fragments, or folders of them, on one HTML page that carries everything in itself, and
prints `PATH N options SIZE`. Show it to the owner with `show PATH`. ~40 times in nine projects
the owner asked for "10 variations… make a site with these variations, I'll look and pick". The
models are `design/brand/tools/{assemble.py,preview.mjs}` in appdock, vaultly and folio.

- Options are labelled A, B, C … (after Z come AA, AB …) in order: files as given, and a
  folder's images, videos and HTML files by name, numbers counted (`v2` before `v10`), without kit's own
  gallery pages. An option is named by its file stem. Where stems repeat, each option is named
  by its path from the folder that holds them all (`kit gallery logos/*/mark.svg` gives
  `L01-thrown-bolt/mark`), with extensions when only those tell them apart.
- `meta.json` in the folder of the first option, or `--meta FILE`, describes the options. It
  holds an optional `title` and optional `options` keyed by files relative to it, each with any
  of `name` (for the card, and in the copied choice with the file:
  `Вариант B · Round seal (seal.svg)`), `notes` (text under the name, line breaks kept), `rank`
  (ranked options come first, ascending, then the rest in their order, before the letters are
  given), `swatches` (`#hex` colours shown as chips with their hex) and `wordmark` (`text`
  beside the mark, in the font file `font` relative to meta.json, a woff2, woff, ttf or otf
  that the page embeds). A key names a file by its exact path, case included on Linux; a
  symlink names its target, and an option given twice gets its meta on both cards. A file left
  off the page is passed over, so a few of a folder's options can be shown with its meta.json.
  A found meta.json that is JSON with neither `title` nor `options` is another tool's and is
  passed over with a warning. A meta.json that cannot be read or is not JSON, an unknown key, a
  key that names no file, a bad colour, or a font that cannot be read or whose bytes are not of
  its kind exits 2 naming the key. `--title` wins over meta.json's title; the title used must
  not be empty.

  ```json
  {
    "title": "AppDock marks",
    "options": {
      "seal.svg": {"name": "Round seal", "notes": "Works at 16 px.", "rank": 1,
                   "swatches": ["#1f5fd1", "#14161a"],
                   "wordmark": {"text": "AppDock", "font": "fonts/Inter-Bold.woff2"}}
    }
  }
  ```
- An image up to 128 px is an icon: large, and at 16, 24, 32 and 48 px, on light and on dark.
  An SVG draws `currentColor`, and the fill of a mark that sets none, in each background's ink.
  A larger SVG shows on light and on dark, a larger raster image as it is, and an HTML fragment
  in a frame as tall as its content. A fragment whose boxes grow or move with the frame's
  height, as a `100vh` hero or a bar fixed to the bottom does, or that has a fixed box that is
  not hidden, as a header, gets a frame 720 px tall to scroll in. A frame fits when it loads,
  once its fonts load and when the page's width changes. In between it grows with its content
  and takes the 720 px frame when a fixed box shows, as a dialog that opens; content that
  outgrows its fit by more than 720 px keeps the 720 px frame. A fragment carries its styles
  and images in itself, or takes a shared stylesheet from `--css FILE`, repeatable: each HTML
  option gets the files, in the order given, in a `<style>` right after its doctype. Its own
  rules come later in source order and win where specificity and layer are equal. Relative
  `url(...)` files are embedded as `kit shot --css` embeds them, and each option carries its
  own copy of the fonts. Images are unchanged, and `--css` without
  HTML options warns. A file that cannot be read exits 2.
- A GIF counts as an image, and one up to 128 px is an icon. A video goes in unchanged, as an
  image does, and plays on its own, muted and looped, inline (`playsinline`, so it plays in
  Telegram on an iPhone); until it plays, it shows its first frame. Only the videos on screen
  play, the others are paused: on the first frame until they have played, where they stopped
  after. A video carries its bytes as a data address in `data-src`, which the browser does not
  load, and the page's script loads and plays it from a blob address made from them, so the
  page reads each video once, since WebKit does not reliably play or seek an MP4 from a data
  address. Until then the video shows its first frame as a poster, a JPEG up to 640 px wide
  that ffmpeg takes, so a capture at load shows it too; without ffmpeg it is left out with a
  warning. Its size from ffprobe keeps its card from changing height as it loads, in the picture's proportions (a portrait video is as
  tall as 80% of the window at most, not as wide as the card). Its card gives its size,
  duration and bytes (`800×800 · 6.0 s · 1.5 MB`); the size and duration come from one ffprobe
  run that reads no packets, and without ffprobe they are left out with a warning. A length
  ffprobe does not find, as in a one-frame video, is left off the card. A file that is not an MP4 or M4V, WebM or GIF inside, or that
  ffprobe cannot read as a video, exits 2; an ffprobe that fails to run exits 1. The page warns when it passes 25 MB, which a phone opens slowly.
- `--avatar` shows every option, image or video, as Telegram shows a profile picture: a large
  circle (260 px) and a dark (`#17212b`) and a light (`#fff`) chat-list row, each with the
  picture at 54 and 34 px beside the option's name (meta.json's `name`, else the file stem).
  The picture is in the page once: a video's bytes are in the large circle, and each small
  circle is a video of its own from the same blob address, playing while it is on screen (a phone
  pauses a video that left the screen, so the rows play on their own), and an SVG shows its light-background ink on the
  day row and its dark-background ink on the night row. A `wordmark` in meta.json is left out
  with a warning, its font too. An HTML fragment is not a picture, so with `--avatar` it exits 2.
- A card's button picks the option, and the bar at the bottom shows the choice as
  `Вариант B · L02-bitted-l/mark` with a button that copies it for the chat. The page keeps the
  choice when it reloads, for the same set of options, meta.json and `--css`, and follows the system's light or dark
  theme, with a button to switch.
- `--title` names the page, by default meta.json's title or the folder of the first option. The page goes to
  `gallery/TITLE.html` in kit's output directory, or to `--out`: an `.html` file, or a
  directory for `TITLE.html` (any other name, or one that ends in `/`). A page that would
  replace an option, also through a link, exits 2.
