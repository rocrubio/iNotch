# Third-party notices

iNotch is licensed under the [MIT License](LICENSE). It uses the following third-party work.

## Slint

The user interface is built with [Slint](https://slint.dev), used under the
[Slint Royalty-free Desktop, Mobile, and Web Applications License, version 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).
The full text is in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).

That licence asks for attribution in one of two ways. iNotch shows the "Made with Slint" badge on the public page its
installer is downloaded from (the [README](README.md) and each release), and also names Slint in Settings > About.

The licence does not cover embedded systems, distributing Slint on its own, or a program that exposes Slint's APIs.
If you fork iNotch, meet these terms yourself or take Slint under one of its other licences (GPL-3.0 or paid).

## Fluent UI System Icons

The panel icons are vector paths from [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons)
(`ui/icons.slint`).

```
MIT License

Copyright (c) 2020 Microsoft Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Segoe fonts

Segoe UI Variable, Segoe UI and the Segoe icon fonts ship with Windows. iNotch and its installer use the installed
fonts and do not bundle or redistribute them.

## Open-Meteo

Weather forecasts and city search come from [Open-Meteo](https://open-meteo.com), whose data is licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The free API is for non-commercial use; see
[Open-Meteo's terms](https://open-meteo.com/en/terms).

## Rust crates

The licence and copyright texts of every Rust crate linked into `inotch.exe` are in
[THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt), which `installer/notices.py` writes. Most are MIT, Apache-2.0,
Zlib or Unicode-3.0; the exception is Slint (above).

## Rust standard library

`inotch.exe` includes the Rust standard library, under MIT or Apache-2.0, with the libraries it is built from. Their
notices are in `RUST-LIBRARY-NOTICES.html`, which the installer puts beside iNotch (the file Rust itself provides for
the toolchain that built it).

## Microsoft C runtime

The Microsoft Visual C++ runtime is linked into `inotch.exe`, as the Visual Studio licence allows.

## Inno Setup

The installer and uninstaller are made with [Inno Setup](https://jrsoftware.org/isinfo.php),
Copyright (C) 1997-2026 Jordan Russell, portions Copyright (C) 2000-2026 Martijn Laan.
