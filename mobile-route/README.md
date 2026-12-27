# Android private-route experiment

This is an Android-only client executable for Mobile's `prototype/private-android`
branch. Keep the `private-route` hub at `50cb7b3` for the compatibility test.
The client compiles the existing enrollment, signaling, WebRTC, hybrid TLS,
Yamux and gateway code directly. No daemon, admin token or tailnet identity
runs on the phone. Source includes here are a prototype boundary; extract a
shared client library before maintaining multiple production front ends.

For a local test only, set `ANDROID_NDK_HOME`, install `cargo-ndk` and the
`armv7-linux-androideabi`, `aarch64-linux-android` and `wasm32-unknown-unknown`
Rust targets. From this checkout:

```sh
bash mobile-route/build-android ../private-android/android armeabi-v7a
bash mobile-route/build-android ../private-android/android arm64-v8a
```

The build verifies the same WASM digest as the Linux hub. Android extracts
two native executables from the APK. The parent owns the app-private working
directory, calls `request`, supplies the verified digest on stdin to `import`,
and keeps stdin open during `connect`. A successful connect returns three
lines over a private pipe: shell cookie, fixture app cookie, and a one-use
activation URL. **Never log stdout.** The gateway requires the corresponding
HttpOnly cookie before routing even a bootstrap request. It removes the local
cookie before HTTP or WebSocket dispatch. Each process serves one profile
and one test app. Closing the pipe cancels the connection.

The Freenet helper talks to a disposable node through a temporary USB
reverse socket. The helper, WebRTC endpoint, signing identity and authenticated
gateway run on the phone. The helper runs under the same OS account; it
is trusted code. Read [distribution constraints](../rendezvous/README.md)
before packaging. The lab APK must stay local.
