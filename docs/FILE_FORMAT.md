# What the camera records

Sources: GoPro's [GPMF documentation](https://github.com/gopro/gpmf-parser) and
its public Fusion sample, plus the notes in the independent
[fusion-studio-oss](https://github.com/drdoug007/fusion-studio-oss) project.

## Files

| Front card | Back card | Contents |
| --- | --- | --- |
| `GPFR0123.MP4` | `GPBK0123.MP4` | First chapter of clip 0123 |
| `GF010123.MP4` | `GB010123.MP4` | Next chapter, then `GF02…` and so on |
| `*.LRV` | `*.LRV` | Small preview copy, 736×720 |
| | `*.WAV` | Four-channel audio |

Front and back timecode counters can differ even when the recordings are in
sync, so they are not used on their own.

## Lens calibration

Stored in the MP4 at `moov/udta/GPMF`, separate from the motion data track.

| Key | Meaning | Status |
| --- | --- | --- |
| `POLY` | Radius in capture pixels = p0·a + p1·a² + p2·a³ + p3·a⁴, with angle a in radians | Used |
| `MFOV` | Largest calibrated angle from the lens axis, degrees | Used |
| `CTRY` | Vertical centre offset, positive up | Used |
| `CTRX` | Horizontal centre offset. The crop appears to follow it already | Not applied |
| `ANGX/Y/Z` | Back lens rotation, Rx·Ry·Rz, degrees | Used |
| `SHFX/Y/Z` | Back lens position, probably millimetres | Not used yet |
| `CAPW/CAPH` | Captured sensor area | Used |
| `WEWC` | Pairs of encoded and captured width | Used |
| `ACLS`, `ACLB`, `GYRB`, `ORNT` | Motion sensor corrections. The axis order and signs are not known: applied in stored order, `ACLB` made a test clip less level | Not used yet |
| `LCTO`, `LCTR`, `HCTO`, `HCTR` | Unknown | |

"Used" means the model fits what others measured. It still has to be confirmed
on more real recordings.

## Motion data

Stamps can be meaningless: a real recording had one block out of 196 with an
accelerometer stamp of about 1.4 × 10¹⁹. Check them against the block's position in
the video.

Sensor axes, in terms of the front picture (x right, y up, z forward), for
readings a, b, c in stored order:

| Stream | x | y | z |
| --- | --- | --- | --- |
| `GYRO` | b | −c | −a |
| `ACCL` | −b | c | a |

`STMP` gives microseconds on the camera's clock. The first `SHUT` stamp belongs
to the first frame of the block. An uncut recording's first block has one extra
entry from before the video starts, so its stamp must not be used for alignment.
The stamp marks a frame's time, and the picture matches the gyroscope about
27 ms before that stamp. These values were measured by comparing image motion
with the gyroscope on one camera at 5.2K, 30 frames per second.

The `gpmd` track holds gyroscope (3200 Hz), accelerometer (200 Hz),
magnetometer, GPS, exposure time and sensor gain. **It includes the location and
time of the recording**, so exports should leave it out by default.
