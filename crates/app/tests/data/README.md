The image preview's test files (`src/preview.rs`).

- `hello-320.avif`: from Rune (`www/public/img/hello-320.avif`, github.com/anomalyco/rune),
  under its MIT License: Copyright (c) 2026 Anomaly. Permission is hereby granted, free of
  charge, to any person obtaining a copy of this software and associated documentation files
  (the "Software"), to deal in the Software without restriction, including without limitation
  the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
  the Software, and to permit persons to whom the Software is furnished to do so, subject to the
  following conditions: The above copyright notice and this permission notice shall be included
  in all copies or substantial portions of the Software. THE SOFTWARE IS PROVIDED "AS IS",
  WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
  OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
  AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN
  ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE
  OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
- `4x2.jxl`: made with ImageMagick 7.1.2 (libjxl 0.12), lossless, from a 4×2 picture whose top
  half is red and green and bottom half blue and white:
  `magick base.png -quality 100 4x2.jxl`.
- `4x2-orientation-6.jxl`: the same picture on its side, orientation 6 in its header and again
  in its Exif:
  `magick base.png -orient RightTop -quality 100 4x2-orientation-6.jxl`, then
  `exiftool -m -n -Orientation=6 4x2-orientation-6.jxl`.
- `4000x3000.jxl`: a 12 MP picture of one colour, lossy, so the file stays small:
  `magick -size 4000x3000 xc:"#3366aa" -depth 8 -quality 90 4000x3000.jxl`.
