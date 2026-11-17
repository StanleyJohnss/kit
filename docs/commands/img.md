# kit img — image operations

`kit img` reads PNG, JPEG, WebP and SVG and writes PNG, palette PNG (`png8`), JPEG or WebP
without Pillow, ImageMagick, sharp or `sips`: lossless WebP inside kit, lossy WebP through
ffmpeg's libwebp. Box has ~140 scratch copies of these operations
(vaultly alone has 53 different `split.py`), the Mac has ~98 more grid scripts, and box
transcripts hold 957 more inline Pillow snippets.

- `info FILE...`: width×height and size of each file.
- `crop FILE... --box X,Y,W,H` in pixels, or `--frac X,Y,W,H` in fractions of each image, cuts
  the same box out of every file into `NAME-crop`. Files of the same name in different folders
  take as many of their folders as tell them apart: `before/home.png` and `after/home.png` give
  `before-home-crop.png` and `after-home-crop.png`. `--box` and `--frac` repeat, `--box` ones
  first, to cut several regions out of each file: `NAME-crop-1`, `NAME-crop-2`…; a run warns of numbered crops an earlier run left past its last
  one, of `NAME-crop-1` left when it writes the single `NAME-crop`, and of that `NAME-crop` left
  when it writes numbered ones. `--zoom N` enlarges each crop N times (above 0) with `zoom`'s
  filter rule, so nearest-neighbour for a crop of up to 64 px and Lanczos otherwise, and
  `--filter nearest|smooth` picks one. An SVG enlarged without `--filter` has only its box
  drawn at the zoomed size, so the crop stays sharp; with `--filter` its pixels are enlarged.
  `--bg COLOR` flattens transparent frames as in `zoom`.
  A box outside any of the images exits with 2 before anything is written, and so does an `--out`
  with an image extension for several crops (several files or several boxes) without
  `--sheet`: the message is the same command with `--out` naming the directory of that name
  without the extension. `--sheet` also lays the crops out on `crop-sheet.png` beside them, or,
  with an `--out` that has an image extension, on that file in its format with the crops beside
  it in its folder (one file with one box too), each under its name (`home`, or `before/home`;
  with several boxes `home #1`, `home #2`), four across, or with several boxes a row for each
  file. A crop is at most 720 px wide on it and narrower until the sheet fits the pixel limit, as
  on the sheet of `diff DIR_A DIR_B`, and until it fits its format's side (JPEG 65,535 px,
  lossless WebP, which a `.webp` `--out` writes, 16,384). A `crop-sheet.png` that does not fit
  at 16 px is not written, with a warning on stderr; a sheet `--out` names exits with 2 instead, before anything is written. A sheet that
  would replace an input or a crop exits with 2 before anything is written.
- `zoom FILE... --scale N` or `--width W[,W...]`: nearest-neighbour when it enlarges an image
  of up to 64 px, such as an icon of 16–48 px, and Lanczos otherwise; `--filter
  nearest|smooth` picks one. Lanczos works on colours premultiplied by alpha, so transparent
  edges get no dark fringe. Each width of a list is a result of its own, `-w16`, `-w32`…, and
  an SVG is drawn at each, which replaces `rsvg-convert -w`. `--bg COLOR` flattens the result
  onto a colour: `#rgb`, `#rrggbb`, `#rrggbbaa`, `white` or `black`; a colour that is not
  opaque leaves the result partly transparent.
- `slice FILE... --height 2400 --overlap N --scale F`: strips of 2400 px were the most common,
  and pages reach ~17,000 px. A strip repeats the last `--overlap` pixels of the one before,
  and `--scale` resizes each strip. Strips that a longer image left in the same place earlier
  get a warning on the last line.
- `diff A B --threshold 24` compares pixels as they show: by their largest channel difference,
  with colours weighed by alpha, so transparent pixels match whatever colour they hide.
  Identical images print `A = B: identical`, with a warning when a picture of an earlier run
  lies where this one would go. Otherwise kit writes a picture of the difference: red where a
  pixel differs by more than the threshold, amber where it differs by that much or less, and A
  in light grey elsewhere. Images of different sizes lie over each other from the top left
  corner, and the pixels only one of them has are red. The line gives the sizes when they
  differ, the counts, their share of the pixels and the box around the red pixels. Red pixels
  exit with 1.
- `diff DIR_A DIR_B` pairs the PNG, JPEG, WebP and SVG files of two folders and their
  subfolders by relative path, without following linked folders or walking into one folder
  when it sits inside the other. On a volume that ignores case or Unicode normalization, as
  the Mac's do, `Home.png` in A and `home.png` in B are a pair too. kit prints a line per pair
  as above, then a line per file without a pair and a line per `-diff.png` picture or
  `sheet.png` in `--out` that this run neither wrote nor named on a pair's `identical` line.
  That last check reads only the folders of `--out` that mirror a folder holding compared
  images, never the compared folders, and passes over a folder it cannot read. The pictures go
  to `--out`, a directory (by default `img/A-B-HASH-diff/` in the output directory, where A and
  B are the folders' names and HASH tells apart folders of the same names elsewhere), under
  the pair's relative path. A picture keeps its image's extension when another image in the
  folder has the same name without its extension, as `home.png` beside `home.svg` (on the Mac
  also `Home.svg`), or with it, as `home.png` beside `home.png.svg`: then it is
  `home.png-diff.png`. The pairs with red pixels go on `sheet.png` there, a row each: A, B and
  the difference under labels, with images at most 720 px wide, and narrower until the sheet
  fits the 100 million pixel limit; a sheet that still does not fit at 16 px is not written,
  with a warning on stderr. Red pixels in any pair or a file without a pair exit with 1; a
  path that does not exist, an `--out` inside either folder or that is a file, a file and a
  folder, or two folders without images exit with 2. `--json` prints the folders, every pair
  as above, `only_in_a`, `only_in_b`, the sheet (`null` when none is written) and
  `earlier_pictures`: the pictures of those "from an earlier run" lines.
- `convert FILE... --format png|png8|jpeg[:Q]|webp[:Q]`: JPEG at quality 80 by default, `png8`
  a PNG of 256 colours with Floyd-Steinberg dithering, as `kit render --preset og` writes.
  `webp` is lossless; `webp:Q` is lossy at quality Q, encoded by ffmpeg's libwebp at effort 6
  with transparency kept, as folio's sharp script did: a run with a file to encode exits with 3 before it
  writes anything when ffmpeg is missing or built without libwebp. `--width 960,1600,2400` writes
  `NAME-960`, `NAME-1600` and `NAME-2400` of each input; a width above a picture's own is
  skipped with a warning on stderr, while an SVG is drawn at every width; when every width
  of every input is skipped, nothing is written and kit exits with 1. `--bg COLOR`
  flattens as in `zoom`, and replaces the white under JPEG. `--fresh` keeps a result that is
  not older than its input and prints its line with `fresh, kept`, so a rerun over a folder
  of masters writes only what changed. It compares only the times: after a change of quality
  or `--bg`, run once without it. A `--fresh` whose `--out` names the input exits with 2.
- `sheet FILE... --cols N --width W --labels A,B --dark` lays images out in a grid, row by row,
  each under its label: before and after, light and dark themes, frames of a video, icons. The
  labels are the file names unless `--labels` gives one per image. `--cols` is one per image up
  to 4, `--width` scales every image to W px wide (icons up to 64 px with nearest-neighbour),
  and `--dark` puts the sheet on a dark background, for dark themes and light icons. A thin
  line frames each image, so a white page stays visible on white. The type grows with the
  images, so the labels stay readable when the sheet is shown smaller; a label wider than its
  column is set smaller, down to half the size, and cut beyond that. Labels use the first
  installed of Helvetica, Arial, Noto Sans, DejaVu Sans and Liberation Sans, or else the first
  system face that is not monospaced, emoji or symbols; on a machine without fonts the sheet
  has no labels and a warning says so.
- `stats FILE... --box X,Y,W,H | --frac X,Y,W,H --alpha N | --bg COLOR | --brighter N --at X,Y
  --colors N` reads and writes nothing, in place of the probe and pixel scripts of brand-lab and
  acme-mascot. A line per file gives its size, `region X,Y,W,H` when `--box` or `--frac`
  (read as in `crop`) limits it, `box X,Y,W,H` around the content (`box none` when there is
  none), `centre +3.5,-1.0`, the content `coverage` of the region, the mean luma `yavg`,
  the mean colours `content #rrggbb rest #rrggbb` (`none` for no pixels) and `colors`, the
  `--colors` (5) most common colours of the content with their share of it. Coordinates are
  the image's, and `yavg`, `coverage` and the colours count the region only. `centre` is the
  box's centre minus the region's, +x right and +y down, in pixels to the half, so a mark that
  sits in the middle gives `+0.0,+0.0`. With several files a last line, `all N files box
  X,Y,W,H centre +x,+y`, gives the box around the content of all and its centre, for a mark that
  must stay in place; `box none centre none (regions differ)` when the files' pixel regions
  do, as the whole frame or `--frac` gives on images of other sizes, since their boxes don't
  compare; the same `--box` on files of any size compares. Content is one of three rules, and two flags at once exit with 2: the pixels
  with alpha above `--alpha` (0); with `--bg` the pixels that, laid over that opaque colour,
  differ from it by more than 24 in a channel, so `--bg white` gives a dark logo's box on a
  transparent PNG; or with `--brighter` the pixels whose brightest channel, laid over black, is
  above N, for a light mark on a dark frame. Colours of `--bg` and `--brighter` are counted as
  they show over the colour; with `--alpha` as stored, so the colour a transparent pixel hides
  counts in `rest`. A `--bg` that is not opaque exits with 2. `yavg` is
  the mean of 0.299 R + 0.587 G + 0.114 B with alpha ignored, as ffmpeg's
  `format=gray,signalstats` YAVG that folio's `normalize.sh` reads, and comes within 0.5 of it.
  A colour is the mean of the pixels that share their top 5 bits in each channel. A share
  never rounds to 0% or 100%: it shows as `<0.01%` or `>99.9%`. Each `--at X,Y` adds a line
  `X,Y #rrggbbaa` under the file's; a point outside any of the images exits with 2 before
  anything is printed, and so does a box outside any of them. `--json` prints an array with the
  same fields for each file (`region`, `box`, `centre` as `[x, y]`, `content_color`,
  `rest_color`), and for several files a last element `{"all": N, "box": ..., "centre": ...}`, with
  `"reason": "regions differ"` when box and centre are null.
- `level FILE... --mean-luma L --toward COLOR --width W` brings each image to the mean luma L,
  0 to 255, as folio's `normalize.sh` does, so a set of panels sits at one value. The luma is
  measured on the image scaled to 400 px wide, with each pixel weighted by its alpha: on an
  opaque image it is ffmpeg's YAVG, while `stats` and ffmpeg count every pixel, so on a
  transparent image `level` and `stats` give different values. A darker image is blended
  toward the opaque `--toward` (white; folio's paper is `#F3EFE6`), which keeps its hue and
  softens its contrast; the opacity is solved from the two lumas. A lighter one gets a gamma
  from 0.5 to 1 on its luma, as ffmpeg's `eq=gamma`, found by bisection on the 400 px copy:
  the gamma darkens the whites too (255 becomes about 234 at 0.5), and a channel clipped at 0
  can shift the hue. The change is then made at full size and `--width` scales the result
  with Lanczos. When the result misses L by more than 1, as fine halftone or hatching makes
  the 400 px copy mislead, up to three more amounts are tried on full-size results and the
  closest is kept. Transparency is kept, and a fully transparent image is written as it is,
  with a warning. When L lies above the luma of `--toward`, every image is measured before any
  is written, and one darker than L exits with 2. The line ends with
  `yavg 160.2 → 178.0 (lift 0.62)` or `(darken 0.81)`. Warnings say when even a gamma of 0.5
  leaves the image lighter than L (`out of reach`), when the result still misses L by more
  than 1 (`landed at X`), when a lift leaves less than 5% of the image, and when a grey or
  16-bit image is written as 8-bit RGB or RGBA. `--json` adds `yavg_before`, `yavg_after`,
  `mode` (`lift` or `darken`) and `amount`, the image's opacity or the gamma.

An SVG input is drawn through `resvg` at the size it declares, rounded to whole pixels, and
`zoom`, `sheet` and `crop --zoom` draw it at their size, in the shape it declares, rather than scale a smaller
drawing. Its text uses the system fonts, and images it links to are looked up next to it. The
results of an SVG are PNG unless asked otherwise.

Results go to `img/` in the output directory, named after the input with a suffix: `-crop`,
`-x8` or `-w720`, `-part1`, `-part2`…, `-diff`, `-sheet` after the first image, `-level`, and
for `convert` none, or `-960` with `--width`. A `--out` with an image
extension is the file for a single input and a single width (for `slice`, the name the strips start with), and
its extension sets the format; any other `--out` is a directory. Such an `--out` for several
results exits with 2, and the message is the command to run instead: the same flags with
`--out` naming the directory of that name without the extension (`--out crops.png` becomes
`--out crops`), except for `crop --sheet` above. Without `--format` a second line says the
results there keep their inputs' formats, SVG ones becoming PNG, since a directory names none;
it is left out when the inputs already have the format of `--out`. The picture of `diff` and
the sheet are PNG unless `--out` names another format, and `--out` may name none of their
inputs. Without such
an `--out` a result keeps the input's format, and a JPEG input is written at quality 90. JPEG
has no transparency, so transparent pixels go on white.

kit checks every input and result before it writes a result, and exits with 2 for:

- an input that is missing or is not an image, or a path with `..` after a directory that does
  not exist;
- a result that would replace an input, also through a symlink, a hard link or, on the Mac,
  another case of the name, unless `--out` names the single input itself;
- two results with one name, or two names that turn out to be one file;
- an `--out` directory that is a file or lies under one;
- a result with more than 100 million pixels, which kit could not read back, or more than
  WebP's 16384 (lossy 16383) or JPEG's 65535 px on a side;
- an SVG that would be drawn at more than 100 million pixels.

Results have 8 bits per channel. Each goes to a new temporary file that is then renamed, so a
failed write leaves the old file as it was. An existing file keeps its permissions without
set-id bits. A symlink of yours at the result is written where it points, also when that file
does not exist yet; somebody else's symlink is replaced. The files written before a failure are
listed before the error. `--json` prints the files, and for `diff` the sizes, the counts, the
box and the picture.
