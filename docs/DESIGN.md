# Design

## Overview

One Rust program does the work and serves the web interface.

- **Backend:** finds clips, reads metadata, stitches, runs the export queue.
  FFmpeg decodes and encodes.
- **Web interface:** previews and settings. The browser plays the camera's small
  `.LRV` files itself and stitches them with WebGL, using the same maths.
- **Export on the processor** works everywhere and compresses best, but is slow.
- **Export on the graphics card** runs in the browser, so the container needs no
  GPU access. It is many times faster, but needs a browser with hardware encoding.

## Stitching

1. For each output pixel, find the direction it shows (`geom.rs`).
2. Find where that direction lands in each lens image, using the camera's own
   calibration (`lens.rs`).
   The lookup is worked out on a grid and interpolated, because steadied video
   needs a new one for every frame.
3. Sample with bicubic interpolation and blend across the seam (`stitch.rs`).

Rotation, stabilisation and reframing all happen in step 1. Each source image is
therefore resampled only once, and flat video is not made from an intermediate
360° image.

Planes are stitched as YUV, without a trip through RGB.

A small constant yaw error between the lenses remains with factory calibration
alone. `seam.rs` measures it by matching details that both lenses see in eight
frames. It separates a turned lens from parallax, because the two shift details
in different patterns around the seam.

## Close objects at the seam

The lenses sit a few centimetres apart, so close things don't line up. `parallax.rs`
measures the shift for each degree around the seam in every frame, and moves each
image by half of it. The shift fades out away from the seam.

- A path around the seam is chosen that matches well without jumping between
  neighbours. Matches are averaged over time to avoid flicker.
- Weak matches count for nothing. Something that only one lens sees, such as what is
  hidden behind a helmet, can't be aligned and is left alone instead of being bent.

On a test clip, the mismatch on sleeves at the seam fell by about a fifth to a
quarter. Distant things did not change.

## Matching the lenses' brightness

The lenses expose independently, and the difference changes from frame to frame.
`exposure.rs` compares a ring around the seam that both lenses see and produces:

- one overall difference per frame, from mid-tones only
- 32 local differences around the seam, which fade out away from it, because
  flare and haze differ from place to place

Each lens is corrected by half. The curve leaves black and white unchanged, since
a plain multiplication turns blown-out areas grey in one lens. Detail lost to
white in one lens can't be recovered, so a visible edge can remain there.

## Chapters

The camera splits long recordings. Each lens writes to its own card, so the two may
be split at different points. Chapters are therefore joined for each lens separately,
and the lenses are matched frame by frame afterwards. Motion data is aligned with the
video of its own chapter, so it doesn't matter whether the camera's clock runs on.

This was built without a real long recording. It was tested on one clip cut into
chapters at different points per lens: the result matched the uncut clip, including
the sound. It assumes that no frames are lost between chapters.

## Container

- Recordings stay on the browser's machine. The page sends the parts the backend
  asks for, which are held in memory only. Mounting a folder read-only on the
  backend will be possible too.
- The container keeps nothing. Clip settings are saved to and loaded from a
  small file through the browser. It holds no names, locations or calibration, but
  its suggested file name includes the clip number.
- The root filesystem is read-only, and working files go to `tmpfs`.
- FFmpeg exchanges frames with the backend through pipes, not files.
- Exports stream to the browser as a normal download, so nothing is written on
  the machine running the container.
- It runs without root, and is published on the local machine only unless a
  password is set.

Swap can still move `tmpfs` contents to disk, unless the host limits it.

Images are built by GitHub Actions and published with each release, or built
locally from the same `Dockerfile`. `tools/image-test.sh` checks an image under
these restrictions.

## Browser support

Firefox and Chromium-based browsers, including over plain HTTP on a home
network. The basics therefore avoid APIs limited to HTTPS or to Chromium. Export on
the graphics card needs WebCodecs, so it is offered only where that works.

## Reading recordings from the browser

The page gives each file a number and announces its size over a WebSocket. When
the backend needs part of a file, it asks for that 1 MB piece. FFmpeg reads
recordings through a local address that is backed by these requests, so nothing
is uploaded in advance. About 48 MB of recent pieces are kept in memory.

## Export on the graphics card

`export.js` does the heavy work in the page:

1. The server sends the index of both recordings. The page reads and decodes them
   itself with WebCodecs.
2. WebGL stitches each frame with the preview's shader, using bicubic sampling.
3. The brightness difference is measured on the graphics card, and followed with the
   same rules as `exposure.rs`.
4. The browser's hardware encoder compresses the frames.
5. Finished packets go to the server, which writes them into the download together
   with the copied sound (`PacketMuxer` in `mux.rs`).

On a test clip the result matched the processor export at 44 dB PSNR. Browsers offer
few encoder settings, so quality is raised with the bitrate.

## Streaming exports

A download can't be changed after it is sent, but MP4 files normally need their
start updated at the end. `mux.rs` therefore turns FFmpeg's fragmented output into
a series of complete `mdat` boxes followed by the index. The result is an ordinary,
unfragmented MP4 that never needs seeking.

If an export fails, the download is broken off, so that it can't pass for a
complete file.

## Access

Without a password, the server answers only to local host names and to requests from
its own page. That also stops other websites from using it.

`FUSIONSTITCH_PASSWORD` opens it to other computers (`login.rs`):

- Everything except the login page needs a login cookie. Wrong guesses are answered one
  at a time, a second apart.
- The connection switches to HTTPS with a certificate made at start, because browsers
  offer WebCodecs only on secure pages. HTTP/2 is off, as the origin check needs the
  Host header.
- Logins are kept in memory and end with the program.

FFmpeg fetches recordings through a second address that only the same computer (or
container) can reach.

## Stabilisation

`motion.rs` works out the camera's orientation 200 times a second and builds a
steadier view from it.

1. Add up the gyroscope readings.
2. Remove slow tilt drift with the accelerometer. Seen from outside the camera,
   movement averages out over a few seconds and gravity remains. Against vertical
   objects in a test clip, the horizon was off by about 3 degrees. Turns and
   uncorrected sensor errors both contribute.
3. Smooth the direction. The whole recording is known, so smoothing looks ahead
   as well as back and doesn't lag.
4. Add the user's direction, such as 180° to face backwards. With keyframes, it
   glides from one to the next (`aim.rs`, and `follow` in `view.js`).

| Option | Effect |
| --- | --- |
| `--stabilize` | Turns it on |
| `--style` | `natural` (default: 0.3 s, horizon 50), `steady` (1 s, 100) or `glide` (4 s, 100) |
| `--smoothness` | Seconds of smoothing: 0 follows every movement, about 5 glides |
| `--horizon-lock` | 100 keeps the horizon level, 0 tilts with the camera |
| `--heading fixed` | Keeps facing the starting direction. Heading drifts slowly, as nothing corrects it |
| `--sync-ms` | Shifts the motion data if it is out of step |

The sensor reads a picture from top to bottom, not all at once, so movement in the
meantime bends it. The orientation is therefore worked out at five moments of the
readout, and each pixel uses the one for its row (`--readout-ms`). The default of
30 ms comes from one clip: comparing tracked details with the gyroscope gave 36 ± 6 ms,
and the steadied video had the least vertical shake at 30.

Following the GPS direction of travel could be an option later. GPS is no use
indoors or when nearly still, so it can't be the only method.

## 360 metadata

`spherical.rs` writes versions 1 and 2 of Google's spherical video metadata. An
MP4's index normally comes last, so only that small part is rewritten and the
video is not copied a second time.
