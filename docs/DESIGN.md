# Design

## Overview

One Rust program does the work and serves the web interface.

- **Backend:** finds clips, reads metadata, stitches, runs the export queue.
  FFmpeg decodes and encodes.
- **Web interface:** previews and settings. Previews are stitched in the browser
  with WebGL from the camera's small `.LRV` files.
- **Export is CPU only.** It needs no drivers or GPU access, gives the same
  result everywhere, and x264/x265 compress slightly better than hardware
  encoders. The cost is speed.

## Stitching

1. For each output pixel, find the direction it shows (`geom.rs`).
2. Find where that direction lands in each lens image, using the camera's own
   calibration (`lens.rs`).
3. Sample with bicubic interpolation and blend across the seam (`stitch.rs`).

Rotation, stabilisation and reframing all happen in step 1. Each source image is
therefore resampled only once, and flat video is not made from an intermediate
360° image.

Planes are stitched as YUV, without a trip through RGB.

Still open: parallax between the lenses, matching their exposure, stabilisation,
and rolling shutter.

## Container (planned)

- Recordings are mounted read-only.
- The root filesystem is read-only, and working files go to `tmpfs`.
- FFmpeg exchanges frames with the backend through pipes, not files.
- Finished exports are the only thing written to disk.
- It runs without root and listens on the local machine only.

Swap can still move `tmpfs` contents to disk, unless the host limits it.

## 360 metadata

`spherical.rs` writes versions 1 and 2 of Google's spherical video metadata. An
MP4's index normally comes last, so only that small part is rewritten and the
video is not copied a second time.
