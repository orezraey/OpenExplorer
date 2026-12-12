The preview's test files (`src/preview.rs`, `src/preview_pdf.rs`).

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
- `3-pages.pdf`, `3-pages-password.pdf` and `manual.pdf`: written by hand for these tests (PDF
  objects and an xref table put together by a short Python script, no PDF library), with the
  standard Helvetica fonts, which the files don't embed. `3-pages.pdf` has an A4 page with a
  black square 100 pt a side, 100 pt in from its top-left corner; a US Letter page with a black
  bar across its top; and an A4 page turned a quarter (`/Rotate 90`), so it shows 842 × 595.
  `3-pages-password.pdf` holds the first two pages and an upright A4, encrypted with RC4 (40-bit,
  revision 2), user password `secret`. `manual.pdf` is a made-up 12-page user manual (headings,
  paragraphs, a figure of grey boxes) for the PDF scenes in `src/main.rs`. `mixed-sizes.pdf`, made
  the same way, has 40 pages: the first A4 landscape (842 × 595, by its MediaBox), the rest A4
  upright, each with its number in large type under a grey bar, so its pages are of two
  heights. `cjk-japanese.pdf` and `cjk-chinese.pdf`, made the same way, each draw one line twice,
  48 pt from 36 pt in, in a CID font they name but don't embed, so the reader has to find one:
  `KozMinPr6N-Regular` (Adobe-Japan1, encoding `UniJIS-UCS2-H`) with 日本語ひらがなカタカナ, and
  `STSong-Light` (Adobe-GB1, encoding `UniGB-UCS2-H`) with 中文简体字体. Each file's second
  line is a comment holding a NUL byte, so Git keeps it binary and never changes its line ends
  (that would move the offsets in its xref table).
- `clip.mp4`: 2 seconds of ffmpeg's `testsrc2` picture with a `sine` tone, made with ffmpeg
  (Lavf 63.1): H.264 (Constrained Baseline, yuv420p) 320 × 180 at 15 frames a second, and mono
  AAC-LC at 44.1 kHz; 34,723 bytes. The video and audio preview's scenes in `src/main.rs` and
  its tests in `src/preview.rs` play it.
