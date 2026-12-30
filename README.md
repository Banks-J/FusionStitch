# FusionStitch

A free, open source replacement for GoPro Fusion Studio: it turns the front and
back recordings of a GoPro Fusion into 360° or ordinary flat video.

> **Early version.** It works on 5.2K, 30 frames per second footage from one
> camera. Other modes are untested, so reports are welcome.

## Use

Start the container with the command from the latest release, then open
<http://localhost:8080>. Firefox and Chromium-based browsers work.

1. Drop in the front and back recordings, or the whole folder. The chapters of a long
   recording are joined. Include the `.LRV`
   files for a smoother preview.
2. Choose 360 or flat video, the direction to face, and how steady it should be.
3. Optionally trim the clip, and add keyframes to change the direction along the way.
   Settings can be saved to a file and loaded again.
4. Export, on the graphics card for speed or on the processor for the best quality
   for its size. The video arrives as a download, with 360 metadata where it applies.

Recordings are read from your computer as needed. FusionStitch writes nothing to
disk itself; only your browser saves the finished video. Location and time are
left out of it.

Some cutting tools remove the lens calibration from recordings. The page then
asks for any uncut recording from the same camera.

## Not there yet

- Use from another computer, which needs a login
- Photos, spatial audio, rolling shutter correction, and alignment of objects
  close to the seam

## Build it yourself

```
docker build -t fusionstitch .
docker run --rm --read-only --tmpfs /tmp --cap-drop ALL -p 127.0.0.1:8080:8080 fusionstitch
```

Podman works too. Without a container, install FFmpeg, run `cargo build
--release` with a current stable Rust, then `target/release/fusionstitch serve`.

There is also a command line: `fusionstitch stitch FRONT BACK -o OUT.mp4`. See
`fusionstitch --help`.

## Documentation

- [Design](docs/DESIGN.md): how the parts fit together, and why
- [File format](docs/FILE_FORMAT.md): what the camera records
- [Contributing](docs/CONTRIBUTING.md): setup, privacy rules, clean-room rules

## Licence

GPL-3.0. Not affiliated with or endorsed by GoPro.
