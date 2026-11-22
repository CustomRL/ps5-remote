# ps5-remote

An unofficial PS5 Remote Play client for Windows, written in Rust. It streams a
PS5 on the local network to a window: 1080p60 H.265/H.264 decoded on the GPU,
audio, and a DualSense over USB with haptics and light bar. After a PSN
sign-in, the window takes the name and icon of the game being played.

Not affiliated with or endorsed by Sony. PlayStation, PS5 and DualSense are
Sony Interactive Entertainment trademarks.

Needs Windows (tested on 11), a Direct3D 11 GPU with video decoding, and Rust to build.
[STATUS.md](STATUS.md) has the commands to pair and play, and what is tested.

## Credits and license

The protocol code is ported from [chiaki-ng](https://github.com/streetpea/chiaki-ng)
(AGPL-3.0), by its authors. This project is licensed under the GNU Affero
General Public License v3.0 only; see [LICENSE](LICENSE).
