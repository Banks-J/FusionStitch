# FusionStitch

A free, open source replacement for GoPro Fusion Studio: it turns the front and
back recordings of a GoPro Fusion into 360° or ordinary flat video.

> **Early development.** There is no release yet. Stitching and stabilisation work
> from the command line; the web interface comes next.

## Planned

- A web interface, served by one container for Docker and Podman
- 360° export with the metadata players need to recognise it
- Flat video export with stabilisation and a camera direction you choose
- Exports done on the CPU, so it behaves the same on every machine
- Photos, later

## What works now

| Command | What it does |
| --- | --- |
| `fusionstitch scan FOLDER` | Lists clips and checks that both lenses are there |
| `fusionstitch stitch FRONT BACK -o OUT.mp4` | Makes a 360 video |
| `fusionstitch stitch FRONT BACK -o OUT.mp4 --flat 100 --yaw 180` | Makes a flat video, here facing backwards |
| Add `--stabilize` to either | Steadies the view and levels the horizon |
| `fusionstitch calibration FILE` | Shows the lens calibration in an original recording |
| `fusionstitch tag360 FILE` | Marks an equirectangular MP4 as 360 video (changes the file) |

Stitching needs FFmpeg, which the container image includes. `fusionstitch stitch
--help` lists all options.

Some cutting tools remove the lens calibration from recordings. For those clips,
add `--calibration ORIGINAL.MP4` with any uncut recording from the same camera.

## Container image

Releases will include a ready-made image, with the pull command in the release
notes. To build it yourself, run this in a clone (Podman works too):

```
docker build -t fusionstitch .
docker run --rm --network none -v /path/to/footage:/footage:ro fusionstitch scan /footage
```

Without a container: `cargo build --release` with a current stable Rust.

## Documentation

- [Design](docs/DESIGN.md): how the parts fit together, and why
- [File format](docs/FILE_FORMAT.md): what the camera records
- [Contributing](docs/CONTRIBUTING.md): setup, privacy rules, clean-room rules

## Licence

GPL-3.0. Not affiliated with or endorsed by GoPro.
