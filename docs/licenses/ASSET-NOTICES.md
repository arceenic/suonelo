# suonelo asset notices

- The repository's MIT license is in the root `LICENSE` file.
- The suonelo application is licensed under GPL-3.0-or-later and credits the original [HongYue1/qobuz-cli](https://github.com/HongYue1/qobuz-cli) application. The GPL text is in `docs/licenses/APPLICATION-GPL-3.0.txt` and is shipped as `APPLICATION-GPL-3.0.txt`.
- Lucide retains its ISC and Feather-derived MIT notices in `LUCIDE-LICENSE.txt`.
- Space Grotesk retains its OFL-1.1 notice in `SPACE-GROTESK-OFL.txt`.
- The Rust FLAC decoder `decibri-decode` and its dependency `decibri-resampler` retain the Decibri copyright and Apache License 2.0 in `DECIBRI-APACHE-2.0.txt`.
- The pure-Rust JPEG encoder `jpegli-rs` is licensed under AGPL-3.0-or-later (`JPEGLI-RS-AGPL-3.0.txt`).
- The pure-Rust audio decoder `symphonia` is licensed under MPL-2.0 (`SYMPHONIA-MPL-2.0.txt`).
- The Linux ALSA bindings crate `alsa` is dual-licensed under Apache-2.0 OR MIT (`ALSA-APACHE-2.0-MIT.txt`).
- The bounded audio-slot ring `rtrb` 0.3.5 is used under its MIT option (`RTRB-MIT.txt`); it has no runtime dependencies.
- The converted-output resampler `rubato` 0.15.0 is MIT-licensed (`RUBATO-MIT.txt`). Only its sinc resampler is enabled; the optional FFT stack is disabled. Both audio dependencies were evaluated independently and no WaveFlow implementation is incorporated.
- Explore artwork uses `fast_image_resize` 6.2.0 under its MIT option (`FAST-IMAGE-RESIZE-MIT.txt`), with default CPU dispatch and no image bridge or Rayon. Its default `std` dependencies retain their upstream notices.
- Embedded artwork profiles are converted with `moxcms` 0.8.1 under BSD-3-Clause (`MOXCMS-BSD-3-CLAUSE.txt`). The existing image decoder's `zune-core` 0.5.3 and `zune-jpeg` 0.5.15 are also used directly for profile-aware CMYK JPEG input, under their MIT option (`ZUNE-MIT.txt`).
- The supplied header, sidebar, and quality-selector SVGs retain their original artwork and rights. No asset-specific license was supplied with those exports.
- The suonelo logo and native icons use the supplied master artwork.

Qobuz and XANDRIE SA retain their names and marks. Distribution of the application grants no rights to catalog audio or artwork.
