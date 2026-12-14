# The mark in 3D

<p align="center"><img src="xprism-3d.gif" alt="The XPrism mark in 3D, spinning" width="300"></p>

The mark extruded: the thick stroke keeps its facets in the colours of the
spectrum and stands deeper than the two pieces of the thin stroke, which
stop short of it by the same gap as in the flat mark.

| File | Use |
|---|---|
| `xprism-mark.obj`, `xprism-mark.mtl` | The model, for Blender and other 3D programs. Y is up, the mark is about 2 units wide. |
| `spin.c` | A window in which the mark spins. |
| `xprism-3d.gif` | One turn of `spin.c`, for web pages. |
| `make-model.py` | Builds the model and `mark-geometry.h` from the facets of `../icon.svg`. |
| `mark-geometry.h` | The model as C data, for `spin.c`. |

The viewer needs only Xlib and GLX, so it runs on any X server with GLX,
software rendering included:

```sh
cc -O2 -o spin spin.c -lGL -lX11 -lm
./spin                      # q or Escape quits
./spin --size 800           # a larger window
./spin --dump frames 72     # one turn as 72 PPM images, then exit
```

The animation was made from 72 frames at 400 pixels:

```sh
mkdir frames && ./spin --size 400 --dump frames 72
ffmpeg -framerate 24 -i frames/frame-%03d.ppm \
    -vf "split[a][b];[a]palettegen=max_colors=200:stats_mode=full[p];[b][p]paletteuse=dither=sierra2_4a" \
    -loop 0 xprism-3d.gif
```

After changing the mark, run `python3 make-model.py` and rebuild the
viewer.
