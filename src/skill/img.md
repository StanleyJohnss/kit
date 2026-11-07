# kit img

- `kit img info FILE...`: width×height and size, for PNG, JPEG, WebP and SVG.
- `kit img crop FILE... --box X,Y,W,H | --frac X,Y,W,H [--sheet]`: a box out of images.
- `kit img zoom FILE... --scale N | --width W [--filter nearest|smooth] [--bg COLOR]`: enlarge icons pixel by pixel, scale others smoothly.
- `kit img slice FILE... --height 2400 [--overlap N] [--scale 0.5]`: tall captures into strips you can read.
- `kit img diff A B | DIR_A DIR_B [--threshold 24]`: where two images or two folders differ, with a sheet of the changed pairs; exits 1 on differences.
- `kit img convert FILE... --format png|jpeg[:Q]|webp [--width W,...] [--bg COLOR] [--fresh]`: another format or widths; `--fresh` keeps a result newer than its input.
- `kit img sheet FILE... [--cols N] [--width W] [--labels A,B] [--dark]`: a labelled grid, such as before and after or light and dark.
- `kit img stats FILE... [--at X,Y] [--alpha N | --bg COLOR] [--colors N]`: content box, coverage, mean luma, main colours and pixels; `kit img level FILE... --mean-luma L [--toward COLOR] [--width W]`: brings a set of images to one brightness.
