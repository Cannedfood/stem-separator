# Models built into the app

These two files are small enough to be compiled into the program (`include_bytes!`), so the
notes work without a download. Both may be used for anything.

| File | Model | Licence | Used by |
|---|---|---|---|
| `swift_f0.onnx` | SwiftF0, Lars Nieradzik (`lars76/swift-f0`) | MIT | `src/pitch.rs`: bass and vocals |
| `basic_pitch.onnx` | Basic Pitch, Spotify (`spotify/basic-pitch`; the `nmp.onnx` of the `basic-pitch` package) | Apache-2.0 | `src/basic_pitch.rs`: the other pitched stems |

SHA-256:

```
6385e8c2ebc3872e82c9ff5946228de44cd3be77a750ea53698b7dbfe94b0a22  swift_f0.onnx
2c3c1d144bfa61ad236e92e169c13535c880469a12a047d4e73451f2c059a0ec  basic_pitch.onnx
```

The files were taken unchanged from the Python packages of the two projects. The checksums
above are of the files in this folder; they have not been compared against a release of
either project.
