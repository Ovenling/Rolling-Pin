# Additional image-format fixtures

The original WebP, SVG, HEIC and AVIF fixtures are 64×48 with an opaque red
center. The SVG has a transparent outer margin. WebP, HEIC and AVIF were encoded
losslessly from a solid red 8-bit RGB PNG.

- `red.webp`: libwebp 1.6.0 `cwebp -quiet -lossless red.png -o red.webp`.
- `red.heic`: libheif 1.23.1 `heif-enc --lossless -p x265:pools=none
  -p x265:frame-threads=1 red.png -o red.heic`.
- `red.avif`: libheif 1.23.1 / AOM 3.12.1 `heif-enc --avif --lossless
  -p threads=1 red.png -o red.avif`.
- `red.svg`: the checked-in vector source.

`red.heic` is a negative fixture. Tests require the decoder to reject it
even with an `.avif` extension. Supported fixtures are also checked without
extensions and through stdin to exercise detection by content. All fixtures
use the repository's MIT license.

## AVIF with alpha

`alpha-10bit.avif` is a generated 64×48 10-bit AVIF with a translucent
blue left half and an opaque orange right half.

```sh
magick -size 64x48 xc:'#2765e680' -fill '#e66225ff' -draw 'rectangle 32,0 63,47' -depth 10 -define heic:speed=9 -quality 100 alpha-10bit.avif
```

`avif-alpha-rotated.avif` is the 6×4 Pantry rotation fixture. It displays
as a 4×6 image with an opaque top and a translucent bottom after the
container transform.

## JPEG XL

The fixtures use lossless JPEG XL from `cjxl` 0.12.0. `red.jxl` and
`red-container.jxl` encode the same transparent-margin image as a bare
codestream and a container. `red-blue.jxl` has an opaque red first frame and
an opaque blue second frame. `opaque.jxl` is 80×80 and larger than the import
reader's 16 KiB chunks. `linear-srgb.jxl` stores linear RGB (64, 128, 192).
`djxl --color_space=RGB_D65_SRG_Per_SRG` converts its center pixel to sRGB
(137, 188, 225). `gray-alpha.jxl` stores linear grayscale 64 and alpha 127.
`djxl --color_space=Gra_D65_Rel_SRG` converts its grayscale sample to 137.

```sh
magick -size 64x48 xc:none -fill red -draw 'rectangle 8,8 55,39' -strip PNG32:red-alpha.png
cjxl red-alpha.png red.jxl --distance=0 --container=0 --num_threads=1
cjxl red-alpha.png red-container.jxl --distance=0 --container=1 --num_threads=1
magick -delay 10 -size 64x48 xc:red xc:blue -loop 0 red-blue.gif
cjxl red-blue.gif red-blue.jxl --distance=0 --container=0 --num_threads=1
python3 - <<'PY'
from pathlib import Path
from random import Random

Path("opaque.ppm").write_bytes(b"P6\n80 80\n255\n" + Random(42).randbytes(80 * 80 * 3))
Path("linear.ppm").write_bytes(b"P6\n64 48\n255\n" + bytes((64, 128, 192)) * (64 * 48))
Path("gray-alpha.pam").write_bytes(
    b"P7\nWIDTH 64\nHEIGHT 48\nDEPTH 2\nMAXVAL 255\nTUPLTYPE GRAYSCALE_ALPHA\nENDHDR\n"
    + bytes((64, 127)) * (64 * 48)
)
PY
cjxl opaque.ppm opaque.jxl --distance=0 --container=1 --num_threads=1
cjxl linear.ppm linear-srgb.jxl --distance=0 --container=0 --num_threads=1 \
  -x color_space=RGB_D65_SRG_Rel_Lin
cjxl gray-alpha.pam gray-alpha.jxl --distance=0 --container=0 --num_threads=1 \
  -x color_space=Gra_D65_Rel_Lin
```
