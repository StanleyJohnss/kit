# kit render — assets from templates

`kit render TEMPLATE [--preset og|email|card|icons] [--param K=V]... [--batch JSON]` makes
images from an HTML or SVG template and prints one line per file: path, width×height, size, warnings and, at a
pixel ratio other than 1, the `<img width height>` to show it at.

```
$ kit render design/og/og.html --preset og --param 'headline=Pricing for teams and enterprises' --param image=../../public/images/art/feathers-1600.webp
…/kit/render/og-971afc17.png 1200x630 231 KB
$ kit render lockup.html --preset email --param name=AppDock
…/kit/render/lockup-43a01af0.png 276x100 5 KB  <img width="138" height="50">
…/kit/render/lockup-43a01af0-dark.png 276x100 4 KB  <img width="138" height="50">
$ kit render design/og/og.html --preset og --batch cards.json --out public/og
public/og/pricing.png 1200x630 182 KB
public/og/blog/first-post.png 1200x630 179 KB
```

- **HTML.** kit serves the template's repository on 127.0.0.1, from a server inside the
  command that stops with it, and Chromium opens the template there with the parameters in
  its query string and in `window.KIT_PARAMS`. The server serves the repository's root, so
  `../../assets/…` and `../../packages/…` links resolve, symlinks inside the repository
  included, and the template can read its linked stylesheets' rules and fetch its sibling
  files; outside a repository it serves the template's folder. The URL keeps the template's
  own path, so a symlinked template finds its links next to the link; a link to a file
  outside what kit serves exits 2. Paths with a part that starts with `.`, such as `.env` and
  `.git`, are not served, except the template's own folder and file. An HTML page gets a
  UTF-8 charset only when it is valid UTF-8, so a page in another encoding keeps its
  `<meta charset>`. A template the server answers outside 200 to 299 exits 1
  (`the template answered 404`). A page on `http://` cannot load `file://` URLs, so a
  template that links files by an absolute `file://` URL loses them; link them by a relative
  path. It waits for the network to go
  quiet, then for fonts, `window.ready` (a promise, or a function kit calls with the
  parameters) and the fonts it adds, all within `--timeout`; each of these waits gets at least 5 s, even when the network
  or a short `--timeout` has used the time up. Fonts still loading are a warning, and so is
  a page that stopped answering after the capture, or whose call there did not finish though
  the page still answers, so that a reload could not be ruled out. A
  `window.ready` that rejects or does not settle, for a headline longer than the card holds,
  fails the command. kit captures the viewport (`--width`, `--height`, `--dpr`) or the element
  `--selector` names, transparent where the template paints no background. `--scheme
  light,dark` renders each scheme once, the dark one as `NAME-dark`. The template gets none
  of `kit.toml`'s `[page]` settings (consent, `storage`, `cookies`, `reduced_motion`,
  `clock`, `timezone`, `locale`, `init`, `setup`): it opens with the browser's defaults.
- **SVG.** resvg draws it at its own size, or `--width` CSS pixels wide, times `--dpr`. Each
  `{{K}}` or `{{ K }}` in the source is replaced by the value of `--param K=V`, escaped for
  XML; values are not searched for placeholders again, and a `{{K}}` left without a value
  exits with 2. An `.svgz` template is read gunzipped. resvg skips `@media`, so kit applies the
  `@media (prefers-color-scheme: …)` rules of the source itself: the light version takes the
  light ones, and a source with such a rule also gets a dark version, `NAME-dark`, with the
  dark ones.
- `--param dark:K=V` sets a value for the dark version only, over the shared `--param K=V`,
  and adds that version to an SVG, and to an HTML template without `--scheme`. A `--scheme`
  without `dark` exits with 2.
- `--batch FILE` makes several images in one run, and an HTML template's in one browser, such
  as folio's cards for every page and post. FILE is a JSON array of objects: `out` is the
  file's name under `--out`, a directory, without an extension (`blog/first-post`), and the
  other keys are parameters, text or numbers, over the `--param` ones; `dark:K` keys work as
  in `--param`. A name with `..`, an extension or a second time exits with 2, and so does
  `--batch` with an image file as `--out` or with `--preset icons`. Two images that would land
  in one file, such as item `p`'s dark version and an item `p-dark`, or `Post` and `post` on
  the Mac's disk, exit with 2 before any file is written. An image that fails stops the run
  before any file is written, with its `out` in the message.
- The size limit: `--max-kb N` warns on every file larger than N KB and exits with 1 after
  printing them; `--max-kb 0` turns a preset's limit off.
- `--format png|png8|jpeg[:Q]|webp[:Q]`, or the extension of `--out`, picks the format.
  `png8` is a PNG of 256 colours that NeuQuant picks, with Floyd-Steinberg dithering. `webp`
  is lossless, and `webp:Q` lossy at quality Q, which Chromium encodes for an HTML template
  and ffmpeg's libwebp for an SVG one: without it, `--format webp:Q` exits with 3 and the
  `card` preset, also with a `.webp` `--out`, writes lossless WebP with a warning. JPEG has no transparency, so
  transparent pixels go on white; PNG and WebP keep them.
- Files go to `render/` in the output directory, named after the template (`render` when its
  name has no letters, digits or underscores) and, with `--param`, a hash of the parameters'
  values, such as `og-1a2b3c4d.png`, so renders with other values do not overwrite each
  other. Without `--param`, or with a `--out` directory, the name is `og.png`. A `--out` with
  an image extension is the file of a single image, and several images put their suffix
  (`-dark`) before its extension; any other `--out` is a directory. A template kit cannot
  read exits with 2. An image too large for its format exits with 2 before any file is
  written. A save that fails stops the command after the files already written are listed.

Presets set defaults that the flags override:

| Preset  | Viewport  | Ratio | Schemes     | Captures                 | Format    | Limit  |
|---------|-----------|-------|-------------|--------------------------|-----------|--------|
| none    | 1200×630  | 1     | light       | the viewport             | PNG       | none   |
| `og`    | 1200×630  | 1     | light       | the viewport             | `png8`    | 250 KB |
| `email` | 600×600   | 2     | light, dark | the body's first element | PNG       | none   |
| `card`  | 1080×1920 | 1     | light       | the body's first element | `webp:86` | none   |

- `og` warns about a file that is not 1200×630. It writes a palette PNG as folio does with
  sharp, so art cards keep under 250 KB (a 1200×630 gradient: 180 KB, 320 KB in full colour);
  `--format png` gives full colour and `--format jpeg:90` Sundial's JPEG.
- `card` writes lossy WebP at quality 86, as the projects' cards were, from an HTML or an SVG
  template; from an SVG without ffmpeg's libwebp it writes lossless WebP and warns.
- `icons` draws a square SVG, such as `favicon.svg`, at each side of `--sizes`, by default
  16,32,180,1024, and `--out` is their directory. The 180 px icon is `apple-touch-icon.png`,
  16, 32 and 48 are `favicon-N.png`, and the others `icon-N.png`. `--bg COLOR` (as in
  `kit img`) fills the square behind the mark, and `--pad RATIO`, from 0 up to but not
  including 0.5, leaves that share of the side on each edge, so the mark takes (1 − 2·pad) of
  it, centred. The names depend on the side alone, so icons of one side with other settings
  need their own `--out`: acme-dashboard's icons are `--sizes 180,192,512 --bg '#121314'
  --pad 0.19 --out icons` (mark 0.62), and its maskable one `--sizes 512 --bg '#121314'
  --pad 0.25 --out icons/maskable` (mark 0.5). An SVG with a
  `prefers-color-scheme` rule, or a `dark:` parameter, also gets the dark set,
  `favicon-16-dark.png` and so on. It warns once about an SVG that is not square and, unless
  an opaque `--bg` or JPEG fills them, about transparent pixels in the 180 px icon, which iOS
  shows black. `--width`, `--height`, `--dpr`, `--scheme` and `--selector` exit with 2, and
  so do `--sizes`, `--bg` and `--pad` without `--preset icons`.

Sources:

- `~/dev/folio/scripts/render-og.mjs`;
- `~/dev/appdock/scripts/render-email-assets.mjs`;
- `~/dev/polyshop/design/email/images*.mjs`;
- `~/dev/polyshop/design/logo/build.mjs`.
