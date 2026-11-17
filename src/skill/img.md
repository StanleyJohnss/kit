# kit img

- `kit img info FILE...`: width×height and size, for PNG, JPEG, WebP and SVG.
- `kit img crop FILE... --box X,Y,W,H | --frac X,Y,W,H [--zoom N] [--filter nearest|smooth] [--bg COLOR] [--sheet]`: boxes out of images; repeat `--box`/`--frac` for several regions per file, `--zoom` to enlarge them, `--sheet` for a row per file; with `--sheet` a `--out F.png` names the sheet, in its format, and the crops go beside it.
- `kit img zoom FILE... --scale N | --width W [--filter nearest|smooth] [--bg COLOR]`: enlarge icons pixel by pixel, scale others smoothly.
- `kit img slice FILE... --height 2400 [--overlap N] [--scale 0.5]`: tall captures into strips you can read.
- `kit img diff A B | DIR_A DIR_B [--threshold 24]`: where two images or two folders differ, with a sheet of the changed pairs; exits 1 on differences.
- `kit img convert FILE... --format png|jpeg[:Q]|webp [--width W,...] [--bg COLOR] [--fresh]`: another format or widths; `--fresh` keeps a result newer than its input.
- `kit img sheet FILE... [--cols N] [--width W] [--labels A,B] [--dark]`: a labelled grid, such as before and after or light and dark.
- `kit img stats FILE... [--box X,Y,W,H | --frac X,Y,W,H] [--at X,Y] [--alpha N | --bg COLOR | --brighter N] [--colors N]`: content box and its centre offset, coverage, mean luma, mean and main colours and pixels, in a region if asked; several files add a line with the box around the content of all (`none` when their sizes or regions differ); `kit img level FILE... --mean-luma L [--toward COLOR] [--width W]`: brings a set of images to one brightness.
- Every subcommand takes `--out FILE|DIR` (kit's output directory by default) and prints one line per result: path, width×height, bytes. `--box` is in pixels and `--frac` in fractions from 0 to 1; use `--frac` when files differ in size.
- `zoom`: `--scale` is a factor (8, 0.5), `--width` a comma list; `nearest` is the default up to 64 px, `smooth` is Lanczos; `--bg` flattens transparency. `slice` strips default to 2400 px; `--overlap` repeats pixels between strips.
- `convert --format`: `png`, `png8` (256 colours), `jpeg:70`, `webp` (lossless) or `webp:80` (lossy, through ffmpeg); with `--width` each result is `NAME-WIDTH`, and a width above the image's own is skipped.
- `diff --threshold` is the largest channel difference still counted the same (0 to 255). `crop --zoom N` enlarges each crop (nearest up to 64 px, as zoom; an SVG is drawn at the zoom unless `--filter` is given), `--bg` flattens transparency. `stats --alpha N` takes pixels above alpha N as content, `--bg COLOR` those that differ from a background, `--brighter N` those whose brightest channel is above N (one rule at a time); `centre +3.5,-1.0` is the content box's centre minus the region's (+x right, +y down); `--at X,Y` (repeatable) prints a pixel; `--colors N` the N main colours (5); `--json` gives an array of one element per file, plus a last `{"all": N, "box", "centre"}` for several files. `level --mean-luma L` (0 to 255) blends dark images toward `--toward` (white).

Invocations:

- `kit img info public/*.png`
- `kit img zoom icon.png --scale 8`: pixel by pixel, to see an icon's edges.
- `kit img crop shot.png --frac 0,0,1,0.25 --sheet`: the top quarter of each capture.
- `kit img crop frames/*.png --box 40,30,32,24 --zoom 6 --bg black --sheet`: the same spot of every frame, enlarged, in a row each.
- `kit img stats frames/*.png --brighter 70 --box 0,0,512,512`: where a light mark sits in each frame and how far its centre is off.
- `kit img slice runtime/kit/shot/page-1440.png --height 1600 --overlap 100 --scale 0.5`
- `kit img diff before.png after.png` and `kit img diff shots-main shots-branch`
- `kit img convert hero.png --format webp:82 --width 800,1600 --fresh`
- `kit img sheet a.png b.png --labels before,after`

Mistakes:

- Pillow, ImageMagick, `sips` or `convert` for these jobs: kit has no such dependency to find missing.
- Reading a tall capture whole: it is downscaled until text is unreadable; `slice` it, or use `kit shot --look`.
- `kit img convert` with `--width` larger than the image: that width is skipped, not upscaled; use `zoom --smooth`.
- Comparing screenshots by eye when `kit img diff` says exactly where; exit 1 means they differ.
