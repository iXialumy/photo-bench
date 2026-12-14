# Encoder CLI research for photo-bench (JPEG XL, AVIF, WebP, MozJPEG)

Researched 2026-12-14. Every claim cites a primary source. **No changes were made to `iXialumy/photo-bench`.**

## Versions examined and source keys

| Key | What | Version / revision |
|---|---|---|
| **[H-cjxl] [H-djxl]** | `--help` output (`cjxl -h -v -v -v -v`, `djxl -h -v -v`) from the official static Linux release asset `jxl-linux-x86_64-static.tar.lz` | `cjxl v0.13.0 5a7da83` |
| **[JXL]** | https://github.com/libjxl/libjxl/blob/v0.13.0/ | tag v0.13.0 = `5a7da83447212fe4900fc29ce97430b881caa67e` (latest release, 2026-11-11) |
| **[H-avifenc] [H-avifdec]** | `--help` output from the official release asset `linux-artifacts.zip` (v1.4.2) | `Version: 1.4.2 (dav1d [dec]:1.5.3, aom [enc]:3.14.1)` |
| **[AVIF]** | https://github.com/AOMediaCodec/libavif/blob/v1.4.2/ | tag v1.4.2 (latest, 2026-05-26) |
| **[H-cwebp] [H-dwebp]** | `cwebp -longhelp` and `dwebp -h` from the official binary `libwebp-1.6.0-linux-x86-64.tar.gz` (storage.googleapis.com/downloads.webmproject.org) | `1.6.0`, libsharpyuv 0.4.2 |
| **[WEBP]** | https://github.com/webmproject/libwebp/blob/v1.6.0/ | tag v1.6.0 (tag commit dated 2025-07-07; newest tag) |
| **[H-cjpeg]** | usage output of `cjpeg`, built from MozJPEG `master` (no official Linux binaries exist) | reports `mozjpeg version 5.0.0` |
| **[MOZ]** | https://github.com/mozilla/mozjpeg/blob/08265790774cd0714832c9e675522acbe5581437/ | `master` HEAD `0826579` (2025-06-23). The newest tag is v4.1.5 (2023-10-12); the newest GitHub *Release* is v4.1.1. `CMakeLists.txt` on master says `set(VERSION 5.0.0)` ([MOZ]/CMakeLists.txt#L8) |
| **[EXP]** | Experiments I ran with the binaries above on `mozjpeg/testimages/testorig.jpg` (227×149, 4:2:0). I also made a copy with a hand-inserted Exif APP1 (Orientation=6), an XMP APP1 and an ICC APP2 (`test3.icc`, 28,484 bytes) | — |

Line anchors below use these bases, e.g. `[JXL]/tools/cjxl_main.cc#L693-L701`.

---

## 1. JPEG XL: `cjxl` / `djxl` 0.13.0

### 1.1 Quality
- `-d/--distance`: the target visual distance in JND units, range 0.0–25.0. 0.0 is mathematically lossless and is the default for JPEG/GIF input. 1.0 is "visually lossless" and the default for other input. The recommended range is 0.5–3.0 [H-cjxl].
- `-q/--quality`: range 0–100. It is internally mapped to distance; 100 is lossless and 90 is "visually lossless". It is meant to roughly match libjpeg quality, the recommended range is 68–96, and it cannot be combined with `-d` [H-cjxl]. The mapping is `JxlEncoderDistanceFromQuality` ([JXL]/lib/jxl/encode.cc#L1835-L1840):
  - q ≥ 100 → d = 0
  - 30 ≤ q < 100 → d = 0.1 + (100 − q) × 0.09
  - q < 30 → d = 53/3000·q² − 23/20·q + 25

  Computed values: q98 = d0.28, q96 = d0.46, q95 = d0.55, q94 = d0.64, q92 = d0.82, q90 = d1.00, q88 = d1.18, q85 = d1.45, q80 = d1.90.
- `-a/--alpha_distance` sets the alpha channel's distance (default 0.0, lossless) [H-cjxl].

### 1.2 Effort
- `-e/--effort`: range 1–10, default 7. "Higher values allow more computation, generally achieving smaller output at same quality. For lossy encoding, higher effort should achieve more accurate quality" [H-cjxl].
- Effort 11 is only available with `--allow_expert_options`, together with lossless `-d 0` ([JXL]/doc/encode_effort.md; [H-cjxl]).
- What each lossy (VarDCT) level adds ([JXL]/doc/encode_effort.md table):

  | Effort | Adds |
  |---|---|
  | e1–e2 | 8×8 only ("XYB jpeg with ANS") |
  | e3 | better ANS |
  | e4 | coefficient reordering |
  | e5 | variable blocks, adaptive quantization, gabor-like transform, chroma-from-luma |
  | e6 | error diffusion, full variable-block heuristics |
  | e7 | patches/dots |
  | e8 | Butteraugli iterations for adaptive quantization |
  | e9 | more Butteraugli iterations |
  | e10 | more thorough adaptive quantization; disables chunked encoding; uses iterative downsampling |

- For lossy encoding, higher effort does not guarantee smaller files. It improves consistency and may spend more bytes on hard images ([JXL]/doc/encode_effort.md).
- Chunked (streaming) encoding is disabled in these cases ([JXL]/doc/encode_effort.md):
  - images smaller than 2048×2048
  - e7 VarDCT at d ≥ 3.0
  - e8/e9 VarDCT at d > 0.5
  - e10
  - `-p`, `--progressive_dc > 0`, `--patches=1`, `--resampling > 1`, and some other flags

  This affects memory and time on large photos.

### 1.3 Colour, chroma, progressive and metadata options
- **JPEG input defaults to lossless transcoding**: `-j/--lossless_jpeg`, default 1 [H-cjxl].
  - Passing `-q` < 100 or `-d` > 0 while `-j` is still at its default makes cjxl exit with "Must not set quality below 100 in combination with --lossless_jpeg=1" ([JXL]/tools/cjxl_main.cc#L693-L702). [EXP] confirmed this: `cjxl in.jpg out.jxl -q 90` failed and wrote no output.
  - Lossy benchmarks therefore need `--lossless_jpeg=0`, as the photo-bench spec already says.
  - Without `-d`/`-q`, JPEG input gets d = 0 ([JXL]/tools/cjxl_main.cc#L713-L716).
- **Bit depth**:
  - `--override_bitdepth` (0 = use the input bit depth) [H-cjxl].
  - On the decode side, `djxl --bits_per_sample` uses −1 by default for non-PNM formats, meaning "depends on the output format capabilities and the input bit depth (e.g. decoding a 12-bit image to PNG will produce a 16-bit PNG)" [H-djxl].
- **Chroma**: cjxl has no YCbCr 4:2:0/4:4:4 switch. The relevant option is `--resampling=-1|1|2|4|8` ("Resampling for color channels … -1 = apply resampling only for very low quality") [H-cjxl]. JPEG subsampling is only carried over in lossless transcode mode (`-j 1`).
- **Progressive**: `-p/--progressive`, `--progressive_ac`, `--qprogressive_ac`, `--progressive_dc=-1..2`, `--group_order=0|1` [H-cjxl]. `-p` and `--progressive_dc > 0` disable chunked encoding ([JXL]/doc/encode_effort.md).
- **Decode-speed trade-off**: `--faster_decoding=0..4` (default 0) [H-cjxl].
- **Metadata**:
  - Exif, XMP and JUMBF force the container format. `--container=0` strips all metadata ([JXL]/tools/cjxl_main.cc#L1171-L1186).
  - Exif orientation is copied into the codestream orientation field ([JXL]/tools/cjxl_main.cc#L1167-L1169).
  - `-x strip=exif|xmp|jumbf` strips one kind of metadata; `-x icc_pathname=` / `-x exif=` etc. replace it [H-cjxl].
  - `--compress_boxes` (Brotli, default 1) [H-cjxl].
  - **Caveat (pixel path `-j 0`)**: the JPEG reader only reads ICC (APP2) and Exif (APP1) ([JXL]/lib/extras/dec/jpg.cc#L261, #L277). [EXP] confirmed that, with `-j 0`, ICC (28,484 bytes) and Exif (26 bytes, orientation 6) were kept and **XMP was dropped**: `djxl out.jxl out.xmp` wrote 0 bytes. XMP is kept only in lossless transcode, where `enc_jpeg_data.cc` collects it ([JXL]/lib/jxl/jpeg/enc_jpeg_data.cc#L396-L399).
- **Threads**: `--num_threads` (−1 = machine default) [H-cjxl]. `djxl --num_threads` [H-djxl].

---

## 2. AVIF: `avifenc` / `avifdec` 1.4.2 (libaom 3.14.1)

### 2.1 Quality
- `-q/--qcolor Q`: range 0–100, where 100 is lossless. `--qalpha` works the same for alpha [H-avifenc]. The default is 60 ([AVIF]/apps/avifenc.c#L800; the comment there says "Maps to a quantizer (QP) of 25", which is the linear formula).
- `--min/--max` (QP) are deprecated in favour of `-q` [H-avifenc].
- **The quality-to-QP mapping depends on the tune**:
  - Linear formula: `quantizer = ((100 − quality) × 63 + 50) / 100` ([AVIF]/include/avif/avif.h#L1549-L1562).
  - With `tune=iq`, libavif uses its own table `tuneIqQualityToQuantizer` ([AVIF]/src/codec_aom.c#L625-L654).
  - tune=iq is the default for still, non-RGB (non-identity matrix) colour with libaom ≥ 3.13.0 ([AVIF]/src/codec_aom.c#L760-L781). The CHANGELOG lists "Use a quality to quantizer (QP) mapping formula designed for AOM_TUNE_IQ" and "Use AOM_TUNE_IQ by default when encoding still non-RGB color samples with libaom v3.13.0 or later" under 1.4.0 ([AVIF]/CHANGELOG.md#L106-L111). The help text agrees: "Default for color: still non-RGB images (libaom v3.13.0+): iq, otherwise: ssim" [H-avifenc].
  - Without tune=iq (alpha, RGB/identity matrix, or older libaom) the default tune is SSIM for colour or PSNR for alpha, and the linear formula applies ([AVIF]/src/codec_aom.c#L744-L760).
  - QP for the official binary's default path (tune=iq, from the table):

    | -q | 80 | 85 | 88 | 90 | 92 | 93 | 94 | 95 | 96 | 98 |
    |---|---|---|---|---|---|---|---|---|---|---|
    | QP | 15 | 12 | 9 | 8 | 6 | 6 | 5 | 4 | 3 | 2 |

    q92 and q93 give the **same QP (6)**, so a ladder should not contain both.
  - The rate-control mode is libavif's default end-usage `AOM_Q`, and in Q/CQ mode it sets `AOME_SET_CQ_LEVEL` to the quantizer ([AVIF]/src/codec_aom.c#L814-L830, #L986-L988).
- `--target-size` exists, but it is "up to 7 times slower" [H-avifenc].

### 2.2 Speed
- `-s/--speed`: range 0–10, where 0 is slowest; `d`/`default` uses the codec default. The avifenc default is 6 ([H-avifenc]; [AVIF]/apps/avifenc.c#L1437).
- Mapping to libaom ([AVIF]/src/codec_aom.c#L695-L730):
  - `cpu-used = clamp(speed, 0, 9)`, so speed 10 behaves like 9.
  - Still images use `AOM_USAGE_ALL_INTRA` (`useAllIntra` when `AVIF_ADD_IMAGE_FLAG_SINGLE`).
  - Speeds 7–9 only switch to REALTIME usage when the image is not all-intra. libaom ≥ 3.2.0 has all-intra speeds 7–9 (`ALL_INTRA_HAS_SPEEDS_7_TO_9`, #L45-L50).
  - The source comment table "Speed 7–10: RealTime" describes the non-still case.
- The public header says: "Slower should make for a better quality image in fewer bytes" ([AVIF]/include/avif/avif.h#L1522-L1526).
- `-j/--jobs` (default `all`) and `--autotiling` (sets tile rows/columns automatically) [H-avifenc].

### 2.3 Colour, chroma, progressive and metadata options
- **Depth**: `-d/--depth 8|10|12` [H-avifenc].
  - PNG input with no `-d` → 8-bit for 8-bit PNG, otherwise 12-bit ([AVIF]/apps/shared/avifpng.c#L374-L381).
  - 1.4.x adds `-d D,Dext` (8,8 / 12,4 / 12,8) "Sample Transform" files for 16-bit [H-avifenc]. Decoding these needs `avifdec --sato` / `-d 16` ([H-avifdec]; [AVIF]/CHANGELOG.md#L62-L86). Avoid this for compatibility (inference).
- **Chroma**: `-y/--yuv auto|444|422|420|400`. "For JPEG, auto honors the JPEG's internal format, if possible … all other cases auto defaults to 444" ([H-avifenc]; [AVIF]/apps/shared/avifjpeg.c#L145-L166; [AVIF]/apps/shared/avifutil.h#L126).
  - [EXP]: for the 4:2:0 JPEG, the default produced an 8-bit YUV420 AVIF. Adding `-d 10` produced a **10-bit YUV444** AVIF.
  - So with `-y auto` the output chroma format depends on `-d`. **Always pass `-y` explicitly.**
- `--sharpyuv` only applies when the output is 4:2:0 [H-avifenc].
- `-r/--range` defaults to full [H-avifenc].
- `--cicp`/`--nclx` set colour signalling [H-avifenc].
- **Progressive**: `--progressive` makes a layered image [H-avifenc]. It is only meaningful for web delivery.
- **Codec-specific options**: pass them with `-a key=value`, e.g. `-a tune=ssim`, `-a sharpness=`, `-a enable-chroma-deltaq=1` [H-avifenc].
- **Metadata**:
  - Exif, XMP and ICC from the input are kept by default (`ignoreExif = AVIF_FALSE`, [AVIF]/apps/avifenc.c#L1443-L1444).
  - Switches: `--ignore-exif`, `--ignore-xmp`, `--ignore-icc`, and `--exif`/`--xmp`/`--icc FILE` [H-avifenc].
  - For JPEG input, Exif orientation becomes `irot`/`imir` and the Exif orientation tag is rewritten to 1 ([AVIF]/apps/shared/avifjpeg.c#L1401-L1416; [AVIF]/CHANGELOG.md#L114-L115).
  - [EXP] confirmed ICC, XMP and Exif were present, with `irot` = 3, for Orientation = 6.
- **Decoder**:
  - `avifdec -d 8|16` (PNG only) [H-avifdec]. Pass `-d 16` for >8-bit AVIF so samples are not truncated (recommendation).
  - `-u/--upsampling automatic|fastest|best|nearest|bilinear` [H-avifdec].
  - Since 1.4.0, avifdec applies `clap`/`irot`/`imir` when writing PNG/JPEG ([AVIF]/CHANGELOG.md#L77-L78).

---

## 3. WebP: `cwebp` / `dwebp` 1.6.0

### 3.1 Quality
- `-q <float>`: quality factor from 0 (small) to 100 (big), default 75 [H-cwebp].
- Lossy mode: `-q` is mapped non-linearly to a per-segment quantizer from 0 to 127 by `QualityToCompression` ([WEBP]/src/enc/quant_enc.c#L330-L340, #L410-L423).
- With `-lossless`, `-q` instead "control[s] the amount of processing time spent trying to make the output file as small as possible" ([WEBP]/doc/tools.md#L18-L21).
- `-z 0..9` activates the lossless preset [H-cwebp].
- `-jpeg_like` is an experimental option that roughly matches JPEG size [H-cwebp]. It uses `QualityToJPEGCompression` ([WEBP]/src/enc/quant_enc.c#L342-L359).
- `-size`/`-psnr` (with `-pass`) give target-size or target-PSNR modes [H-cwebp].

### 3.2 Method (effort)
- `-m 0..6`: compression method, where 0 is fast and 6 is slowest; default 4 ([H-cwebp]; validated in [WEBP]/src/enc/config_enc.c#L105).
- Lossy RD levels:
  - m ≥ 3: basic RD optimization
  - m 5: trellis
  - m 6: trellis on all decisions

  ([WEBP]/src/enc/webp_enc.c#L104-L107)
- The official docs say: "You can try -m 5 or -m 6 to explore more (time-consuming) encoding possibilities" ([WEBP]/doc/tools.md, "Encoding tool").
- `-mt` enables multi-threading [H-cwebp].

### 3.3 Colour, chroma, progressive and metadata options
- **Lossy WebP is always 8-bit YUV 4:2:0**: the encoder converts to `WEBP_YUV420` ([WEBP]/src/enc/picture_csp_enc.c#L492). There is no 4:4:4 or >8-bit lossy mode.
  - `-sharp_yuv` gives a "sharper (and slower) RGB->YUV conversion" [H-cwebp].
  - The maximum dimension is 16383 px (`WEBP_MAX_DIMENSION`, [WEBP]/src/webp/encode.h#L298).
- `-preset default|photo|picture|drawing|icon|text` "must come first, as it overwrites other parameters" [H-cwebp]. `photo` sets sns = 80, filter_strength = 30, filter_sharpness = 3 and enables dithering preprocessing ([WEBP]/src/enc/config_enc.c#L71-L76).
- `-af` (auto filter), `-sns`, `-f`, `-sharpness` [H-cwebp].
- WebP has no progressive mode (`dwebp -incremental` is only a decoding test mode [H-dwebp]).
- **Metadata**: `-metadata all|none|exif|icc|xmp`, **default none** [H-cwebp]. [EXP]: the default dropped everything, and `-metadata all` kept ICC, EXIF and XMP chunks (checked with `webpinfo`).
- **Decoder**: `dwebp` writes PNG by default. `-nofancy` turns off the fancy 4:2:0 upsampler and `-nodither` turns off dithering [H-dwebp]. Keep the defaults for metric decoding (recommendation).

---

## 4. MozJPEG: `cjpeg` (master, version 5.0.0-dev)

### 4.1 Quality
- `-quality N[,...]`: range 0–100, "5-95 is most useful range", default 75 [H-cjpeg]. It scales the quantization tables.
- A comma-separated list sets separate luma and chroma quality ([MOZ]/usage.txt#L130-L150).
- "-quality 100 will generate a quantization table of all 1's … For most images, specifying a quality value above about 95 will increase the size of the compressed file dramatically" ([MOZ]/usage.txt#L114-L120).
- The default base table is #3, Robidoux/ImageMagick. `-quant-table 0..8` changes it ([H-cjpeg]; [MOZ]/README-mozilla.txt, JINT_BASE_QUANT_TBL_IDX).

### 4.2 Effort
- **MozJPEG has no effort or speed level.** By default (`JCP_MAX_COMPRESSION`) it enables progressive mode, optimized Huffman, scan optimization (jpgcrush-style) and trellis quantization ([MOZ]/README-mozilla.txt#L4-L9, #L80-L95, #L152-L156). This means `-optimize -progressive` in the photo-bench spec example are redundant, but harmless.
- Speed and size are traded with switches instead [H-cjpeg]:
  - `-fastcrush` (no scan optimization)
  - `-notrellis` / `-notrellis-dc`
  - `-dc-scan-opt 0|1|2`
  - `-revert` (plain libjpeg-turbo defaults: baseline, no mozjpeg extensions; [EXP] produced SOF0 baseline)
- Trellis tuning: `-tune-psnr|-tune-hvs-psnr (default)|-tune-ssim|-tune-ms-ssim` [H-cjpeg].

### 4.3 Colour, chroma, progressive and metadata options
- **Chroma subsampling depends on quality (not documented in usage.txt)**. When `-sample` is not given ([MOZ]/rdswitch.c#L562-L570, commit 3a86fa5b, 2017, also in v4.1.5):
  - quality ≥ 90 → 1×1 (4:4:4)
  - 80–89 → 2×1 (4:2:2)
  - otherwise the libjpeg default 2×2 (4:2:0)

  `usage.txt` still says the default is 2×2 ([MOZ]/usage.txt#L156-L157). [EXP]: q75 gave 2x2, q85/q89 gave 2x1, and q90/q95 gave 1x1. JPEG input behaved the same, independent of the source's 4:2:0.
  - A ladder that crosses q90 changes chroma format and quality at the same time. Pin `-sample 1x1` (or `2x2`) to separate the two.
  - `-sample` must be applied after the quality defaults; cjpeg handles this itself ([MOZ]/cjpeg.c#L739-L745).
- **Progressive**: on by default; `-baseline` disables it [H-cjpeg].
- **Precision**: `-precision 8|12|16` (12-bit JPEG has poor decoder support; 16 requires `-lossless`) [H-cjpeg]. Use 8 (recommendation).
- **Input**:
  - cjpeg accepts JPEG input directly (`case 0xff`). It decodes and re-encodes from pixels, because `JPEG_RAW_READER` is 0 ([MOZ]/cjpeg.c#L145-L148; [MOZ]/cdjpeg.h#L24).
  - Other inputs are dispatched by magic byte: BMP, GIF, PPM, PNG and Targa, each only when compiled in ([MOZ]/cjpeg.c#L104-L148).
- **Metadata**:
  - For JPEG and PNG input, `copy_markers = TRUE`. All saved APPn/COM markers are copied, except a duplicate JFIF APP0 ([MOZ]/cjpeg.c#L136-L148, #L960-L980; [MOZ]/rdjpeg.c#L65-L68).
  - [EXP]: Exif APP1, XMP APP1 and ICC APP2 were all kept (output SOF2, 1×1).
  - `-icc FILE` embeds a profile [H-cjpeg].
  - For PPM input nothing is copied (inference from the code paths). Feed JPEG directly to keep the profile, as the spec requires.

---

## 5. Suggested ladders (budget: 20–25 configurations)

These follow the photo-bench spec targets (mean SSIMULACRA2 ≥ 95, P5 ≥ 92) and its initial matrix. The ranges are chosen to bracket that target. **The cross-codec placement is my inference, not sourced**: the spec says the scales are not comparable, so measured scores decide.

| # | Codec | Fixed flags | Ladder | Count |
|---|---|---|---|---|
| 1–4 | JXL | `--lossless_jpeg=0 -e 7` | `-d 0.5, 0.75, 1.0, 1.25` (≈ q95.6/92.8/90/87.2) | 4 |
| 5–6 | JXL | `--lossless_jpeg=0 -e 9` | `-d 0.75, 1.0` (effort sensitivity; e9 adds Butteraugli iterations, docs) | 2 |
| 7–10 | AVIF | `-s 4 -d 10 -y 444` (explicit `-y`, see §2.3) | `-q 85, 90, 94, 96` (QP 12/8/5/3 under tune=iq; skips the q92/q93 duplicate) | 4 |
| 11–12 | AVIF | `-s 2 -d 10 -y 444` | `-q 90, 94` (speed sensitivity) | 2 |
| 13–16 | MozJPEG | `-sample 1x1` (defaults already progressive + trellis + optimized Huffman) | `-quality 88, 91, 94, 97` | 4 |
| 17 | MozJPEG | `-sample 2x2` | `-quality 94` (cost of 4:2:0 at high q) | 1 |
| 18–20 | WebP | `-m 6 -sharp_yuv -metadata all` (order: `-preset photo` first, if used) | `-q 88, 93, 97` | 3 |
| 21 | WebP | `-m 4 -sharp_yuv -metadata all` | `-q 93` (method sensitivity) | 1 |
| | | | **Total** | **21** |

The remaining 1–4 slots can go to `cjxl -e 7 -d 1.5` (a cheaper fallback point), `avifenc -s 6 -q 90` (the encoder default speed), or `avifenc -y 420 -q 94` (to measure the chroma cost). If WebP is out of scope (the spec lists only JXL, AVIF and MozJPEG), drop rows 18–21 and add these instead.

---

## 6. Incompatibilities and caveats (summary)

1. **cjxl and JPEG input**: lossless transcoding is the default. Any `-q` < 100 or `-d` > 0 without `--lossless_jpeg=0` makes cjxl exit ([JXL]/tools/cjxl_main.cc#L693-L702; [EXP]).
2. **cjxl `-j 0` drops XMP** from JPEG input. Only ICC and Exif survive ([JXL]/lib/extras/dec/jpg.cc#L261-L277; [EXP]). Re-inject it with `-x xmp=FILE` [H-cjxl] if XMP must be kept.
3. **avifenc `-y auto` changes with `-d`**: 8-bit gives the JPEG's 4:2:0, while `-d 10` gives 4:4:4 ([EXP]; §2.3).
4. **avifenc `-q` → QP is not linear under tune=iq**, and some adjacent q values share a QP, e.g. 92 and 93 → 6 ([AVIF]/src/codec_aom.c#L625-L638). Setting `-a tune=ssim` changes both the tune and the mapping ([AVIF]/src/codec_aom.c#L740-L792).
5. **Orientation is handled three ways** ([JXL]/tools/cjxl_main.cc#L1167-L1169; [AVIF]/apps/shared/avifjpeg.c#L1401-L1416):
   - JXL stores the orientation field.
   - AVIF converts it to `irot`/`imir` and resets Exif to 1.
   - MozJPEG and WebP copy Exif unchanged.

   Normalize orientation before metric comparison. Whether `djxl` applies orientation to PNG output was not verified.
6. **WebP lossy is limited to 8-bit 4:2:0 and 16383 px** ([WEBP]/src/enc/picture_csp_enc.c#L492; [WEBP]/src/webp/encode.h#L298). Metadata is off unless `-metadata` is passed [H-cwebp].
7. **MozJPEG sampling changes with quality** at 80 and 90 unless `-sample` is set ([MOZ]/rdswitch.c#L562-L570). The usage.txt description is outdated.
8. **MozJPEG has no release that matches "current"**: master reports 5.0.0, the newest tag is v4.1.5 and the newest GitHub Release is v4.1.1, and there are no official binaries (table above). Record the commit hash in benchmark metadata. The quality-dependent sampling behaviour is also in v4.1.5 (checked with `git merge-base`).
9. **AVIF 16-bit Sample Transform files** (`-d 12,4` etc.) need `avifdec --sato` / `-d 16` ([H-avifdec]; [AVIF]/CHANGELOG.md#L62-L86). Other decoders may only show the 12-bit base layer (inference). Avoid them.
10. **JXL memory and time** rise sharply at e10, and with `-p` or `--progressive_dc`, because chunked encoding is disabled ([JXL]/doc/encode_effort.md).

---

## 7. Metric inputs (SSIMULACRA2, Butteraugli) and decoder outputs for comparison

Additional source keys:
- **[SSIM2]** https://github.com/cloudinary/ssimulacra2/blob/81feacf6a5b0bbd7ec11b4a881a4615033ab0b10/ (HEAD, 2025-05-05). Its `src/ssimulacra2_main.cc` differs from libjxl's only in includes and memory-manager plumbing (diff checked), and it builds against libjxl.
- **[BA-old]** https://github.com/google/butteraugli/blob/71b18b636b9c7d1ae0c1d3730b85b3c127eb4511/ (HEAD, 2019-03-19).
- **[H-ssimulacra2] [H-butteraugli]** usage output of `ssimulacra2` and `butteraugli_main` from the same official libjxl v0.13.0 static release as `cjxl`.
- **[H-djpeg]** `djpeg -h` from the MozJPEG master build.
- The libjxl tools are in [JXL] (`tools/ssimulacra2*.cc`, `tools/butteraugli_main.cc`).

### 7.1 SSIMULACRA2 (`ssimulacra2 original distorted`, libjxl v0.13.0)
- **Accepted inputs**: any format libjxl's `SetFromBytes` decodes, detected by signature ([JXL]/tools/ssimulacra2_main.cc#L89-L93; [JXL]/lib/extras/dec/decode.cc#L123-L180, #L240-L247). That covers PNG/APNG, JPEG, PPM/PGM/PAM/PFM, PGX, GIF, EXR and JXL. It is not limited to PNG, although the usage text says `original.png distorted.png` ([H-ssimulacra2]; [SSIM2]/README.md "Usage").
- **Rejected inputs**: dimensions that differ ("Image size mismatch") and images smaller than 8×8 ([JXL]/tools/ssimulacra2_main.cc#L95-L102).
- **Colour handling**:
  - Both images are converted with the CMS to **linear sRGB** (gray stays gray), then to XYB ([JXL]/tools/ssimulacra2.cc#L479-L486; README "XYB color space", "Downscaling is done in linear color").
  - Embedded ICC profiles are honoured ([JXL]/lib/extras/dec/jpg.cc#L261-L276). [EXP]: identical pixels tagged with a different ICC profile scored 91.79 instead of 100.
  - Untagged inputs default to sRGB: `ColorHints` is empty, and for JPEG the reader falls back to sRGB ([JXL]/tools/ssimulacra2_main.cc#L89; [JXL]/lib/extras/dec/jpg.cc#L262-L275).
- **Bit depth**: PNG is read as 8- or 16-bit (`bit_depth > 8 ? UINT16 : UINT8`, [JXL]/lib/extras/dec/apng.cc#L1013-L1020). The metric then runs on float images ([JXL]/tools/ssimulacra2.cc#L459-L486). So 16-bit PNG and PFM are valid intermediates.
- **Alpha**: if the original has alpha, both images are blended over backgrounds 0.1 and 0.9 and the worse score is reported ([JXL]/tools/ssimulacra2_main.cc#L104-L120; [JXL]/tools/ssimulacra2.cc#L249-L258).
- **Orientation is not applied**: the JPEG reader sets the orientation to identity ([JXL]/lib/extras/dec/jpg.cc#L297; [JXL]/lib/extras/dec/decode.cc#L133). [EXP]: a JPEG with only an Exif Orientation=6 tag added scored 100 against the untagged original.
- [EXP]: scoring the original JPEG directly gave the same result (100) as scoring `djpeg -pnm` output of it. Feeding JPEG directly is possible, but the reference decode then depends on libjxl's JPEG reader.

### 7.2 Butteraugli
- **`butteraugli_main reference distorted` (libjxl v0.13.0, maintained in the libjxl tree)**:
  - It uses the same `SetFromBytes` loader, so the same input formats as §7.1 ([JXL]/tools/butteraugli_main.cc#L64-L87). It exits on width or height mismatch (#L88-L97).
  - "images get converted to linear sRGB for butteraugli. Images without attached profiles (such as ppm or pfm) are interpreted as nonlinear sRGB" ([H-butteraugli]; [JXL]/tools/butteraugli_main.cc#L155-L158).
  - `--colorspace` gives a hint for untagged input, e.g. `RGB_D65_SRG_Rel_Lin` ([H-butteraugli]; #L64-L67).
  - `--intensity_target` defaults to **80 nits** for SDR, or the file's intensity target for PQ/HLG ([JXL]/tools/butteraugli_main.cc#L103-L111).
  - Output: the max-norm distance, a `--pnorm` (default 3) value, and optional `--distmap`/`--rawdistmap` ([JXL]/tools/butteraugli_main.cc#L118-L125; [H-butteraugli]).
  - **Alpha**: it is called with `ignore_alpha=false`. If either image has alpha, the score is computed on black and on white backgrounds and the two are combined ([JXL]/lib/jxl/enc_comparator.cc#L98-L135).
  - Orientation: same loader, so not applied (inference from §7.1).
- **Legacy `google/butteraugli`**: accepts only PNG and JPEG ([BA-old]/butteraugli/butteraugli_main.cc#L365), as 8-bit RGB(A) ([BA-old]/butteraugli/butteraugli_main.cc#L16, #L43).
  - It ignores embedded profiles and always applies the sRGB curve ("TODO: Figure out if it is a good idea to fetch the gamma from the image", #L396-L401).
  - It overlays alpha on black and white (#L398-L420).
  - The README calls it "a research tool more than a practical tool", tuned "roughly corresponding to jpeg qualities 90 to 95" ([BA-old]/README.md). **Prefer libjxl's `butteraugli_main`** (recommendation).

### 7.3 Decoder outputs usable as metric inputs

| Decoder | Pixel formats it can write | Depth | ICC in output | Orientation | Sources |
|---|---|---|---|---|---|
| `djxl` 0.13 | PNG, APNG, JPEG, PPM/PGM/PNM/PAM, PFM, PGX, EXR, NPY | `--bits_per_sample`: −1 by default for non-PNM formats (8-bit source → 8-bit PNG; >8-bit → 16-bit PNG); 0 (original depth) for PNM | PNG gets `iCCP` + `cICP`. `--color_space=` converts to a target space | **Applied** (`keep_orientation=false` by default; djxl has no CLI switch for it) | [H-djxl] L6-L14, L25-L34; [JXL]/lib/extras/dec/jxl.h#L41, jxl.cc#L217, #L645-L650; [EXP] (227×149 Orientation=6 source → 149×227 PNG with iCCP/cICP) |
| `avifdec` 1.4.2 | PNG, JPEG (8-bit, lossy), Y4M | `-d 8\|16` (PNG only). [EXP]: a 10-bit AVIF became a 16-bit PNG by default | PNG gets `iCCP`, `eXIf` and XMP `iTXt` | **Applied** (`clap`/`irot`/`imir` since 1.4.0); no switch to disable it | [H-avifdec]; [AVIF]/apps/shared/avifpng.c#L749, #L808, #L831; [AVIF]/CHANGELOG.md#L77-L78; [EXP] (149×227) |
| `djpeg` (MozJPEG master) | PPM/PGM (default), BMP, GIF, Targa; **no PNG** | 8-bit for 8-bit JPEG | **None in the image file**; `-icc FILE` extracts it separately | Not applied | [H-djpeg]; [EXP] |
| `dwebp` 1.6.0 | PNG (default), PAM (RGBA), PPM, BMP, TIFF, PGM/YUV (raw YUV) | 8-bit | **None** (the writer has no ICC code; [EXP] PNG has only IHDR/IDAT/IEND, even with an ICCP chunk in the WebP) | Not applied (227×149 kept) | [H-dwebp]; [WEBP]/imageio/image_enc.c (no iCCP); [EXP] |

### 7.4 Consequences for photo-bench (inferences from the facts above)
1. **Orientation mismatch**:
   - `djxl` and `avifdec` rotate Exif-oriented photos, while the metric tools read the original JPEG unrotated and exit on size mismatch (§7.1–7.3).
   - When the dimensions happen to match (orientation 3 = 180°, or a square image), the comparison would silently be wrong.
   - So: build the reference from the source JPEG with orientation applied. Pass it to the metric as a PNG, and apply the same transform to outputs from decoders that do not rotate (`djpeg`, `dwebp`).
2. **ICC loss**:
   - `dwebp` and `djpeg` outputs carry no profile, so the metrics treat them as sRGB.
   - For non-sRGB sources (e.g. Adobe RGB), either attach the source ICC to the decoded PNG or convert all images, reference included, to sRGB before measuring. Otherwise the colour error is measured, not the compression error.
3. **Use one lossless intermediate**: PNG, 16-bit where the decoded depth is >8 (`avifdec -d 16`, djxl −1), or PFM. Both metrics accept these, and convert internally to linear sRGB floats.
4. **Alpha** is irrelevant for JPEG sources. Both tools only blend when an alpha channel is present.

---

## 8. Interpreting `butteraugli_main` scores (libjxl v0.13.0)

### 8.1 What the two printed numbers are
- **Line 1, the "max norm"**: `butteraugli_main` prints `distance` with `%.10f` ([JXL]/tools/butteraugli_main.cc#L114-L118). This is the **maximum** of the per-pixel difference map: `ButteraugliScoreFromDiffmap` returns the largest diffmap value ([JXL]/lib/jxl/butteraugli/butteraugli.cc#L1954-L1964).
  - With alpha present, the comparator scores on black and on white backgrounds (§7.2).
- **Line 2, `<p>-norm`**: `ComputeDistanceP(distmap, params, p)`, with `--pnorm` defaulting to 3 ([JXL]/tools/butteraugli_main.cc#L120-L122; [H-butteraugli]).
  - For p = 3 it computes the mean over all pixels of d³, d⁶ and d¹², takes the 3rd, 6th and 12th roots, and averages the three: `v /= 3.0` ([JXL]/lib/extras/metrics.cc#L42-L119).
  - It is therefore a high-order average, between the mean and the max, that still emphasises the worst regions.
- **Official description** ([JXL]/doc/benchmarking.md#L62-L71): "`Max norm` indicates the maximum psychovisual error in the decoded image (larger is worse). `pnorm` is a similar summary of the psychovisual error, but closer to an average, giving less weight to small low-quality regions." The same document defines `QABPP = BPP × Max norm` and uses `BPP × pnorm` as "a figure of merit for the codec".

### 8.2 Documented thresholds and calibration
- **1.0 is the documented "visually lossless" point, on the max scale**:
  - libjxl's API defines the encoder distance as the "target max butteraugli distance … 1.0 = visually lossless. Recommended range: 0.5 .. 3.0" ([JXL]/lib/include/jxl/encode.h#L1474-L1480).
  - `cjxl -d` is described as "Target visual distance in JND units" [H-cjxl].
- **The fuzzy class boundary is at 1.0**: `ButteraugliFuzzyClass` puts its "ok" class boundary at score 1.0, where the class equals 0.7777. Scores below 1.0 map to 0.78–2.0 ("2.0 for a perfect match, 1.0 for 'ok', 0.0 for bad"). The header says "the class boundary location is based on human raters, but the slope is arbitrary" ([JXL]/lib/jxl/butteraugli/butteraugli.h#L97-L109; [JXL]/lib/jxl/butteraugli/butteraugli.cc#L2085-L2103).
- **`--distmap` heatmap colour boundaries**: `good = ButteraugliFuzzyInverse(1.5)` and `bad = ButteraugliFuzzyInverse(0.5)` ([JXL]/tools/butteraugli_main.cc#L125-L128). These compute to about **0.717** and **1.156** (my evaluation of the source formula). They are visualisation boundaries, not documented pass/fail gates.
- **No numeric constants behind the comments**: the header says "diffvalue smaller than kButteraugliGood … observed as the same image … larger than kButteraugliBad … difference can be observed" ([JXL]/lib/jxl/butteraugli/butteraugli.h#L72-L77; same text in [BA-old]/butteraugli/butteraugli.h#L67-L72). Neither tree defines those constants; grep finds only the comments. The legacy README names the classes 'great', 'acceptable' and 'not acceptable' but gives no numbers, and says it was tuned "roughly corresponding to jpeg qualities 90 to 95" ([BA-old]/README.md).
- **The p-norm has no documented threshold**. It is only described as a summary and a figure-of-merit input ([JXL]/doc/benchmarking.md#L62-L71).
- **Viewing conditions**: scores assume `intensity_target` = 80 nits for SDR input ([JXL]/tools/butteraugli_main.cc#L103-L111). That parameter is the "Number of nits that correspond to 1.0f input values" ([JXL]/lib/jxl/butteraugli/butteraugli.h#L42-L43). Thresholds only hold for the same setting.
- **[EXP] illustration** (227×149 `testorig.ppm`, e7; one small image, not a calibration):

  | Encode | Max norm | 3-norm | SSIMULACRA2 |
  |---|---|---|---|
  | cjxl d0.5 | 0.525 | 0.272 | 93.85 |
  | cjxl d1.0 | 1.000 | 0.474 | 91.20 |
  | cjxl d1.5 | 1.327 | 0.639 | 88.35 |
  | cjxl d2.0 | 1.629 | 0.807 | 85.79 |
  | MozJPEG q90 | 1.034 | 0.363 | 93.55 |
  | MozJPEG q95 | 0.643 | 0.265 | 94.99 |

  cjxl's max-norm tracks `-d` closely at low distances, as the API definition implies. The 3-norm is about half the max.

### 8.3 Recommended hard gate (inference from 8.1–8.2)
- **Gate on the max-norm (line 1), not the 3-norm.**
  - It is the only scale with documented anchors: the API's "1.0 = visually lossless" and the fuzzy-class boundary at 1.0.
  - It is worst-case by construction, which suits a "no visible damage anywhere" gate.
  - The 3-norm has no threshold and down-weights small bad regions (benchmarking.md), so it is better used for ranking or reporting.
- **Conservative per-image gate**: max-norm **≤ 1.0** at the default 80-nit intensity target, with all images in the same colour space (see §7.4).
  - For extra margin, use max ≤ 0.9: 0.92 is the score at FuzzyClass = 1.0.
  - For a tighter target, use ≤ 0.72, the heatmap's "good" bound.
  - These margins are judgement calls, not documented thresholds.
- **Keep SSIMULACRA2 as the primary score** (the spec's mean ≥ 95 / P5 ≥ 92) and Butteraugli max as a veto. In the illustration above, max ≤ 1.0 was *less* strict than SSIMULACRA2 ≥ 95.
- **Max-norm is a single-pixel extreme**, so it is sensitive to isolated outliers (inference from the `std::max` reduction). Log the 3-norm, and keep `--rawdistmap` for audits when a gate fails.
