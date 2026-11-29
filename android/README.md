# BLANE for Android (sample app)

A deliberately small Kotlin app that shows how to drive the Rust core
(`crates/blane-mobile`) through JNI: connect to a relay, send messages, run
slash commands and send files.

```
android/
├── app/src/main/java/com/dxhm/blane/Native.kt        JNI declarations
├── app/src/main/java/com/dxhm/blane/MainActivity.kt  UI + event loop
├── app/src/main/jniLibs/                             libblane_mobile.so per ABI (generated)
└── build.gradle.kts                                  compileSdk 34, minSdk 24
```

## Build

1. Build the native libraries (needs the Android NDK):

   ```bash
   export ANDROID_NDK_HOME=$HOME/android-ndk-r27c
   ./scripts/build-android.sh          # or: cargo ndk -o android/app/src/main/jniLibs ...
   ```

   That produces `arm64-v8a`, `armeabi-v7a` and `x86_64` copies of
   `libblane_mobile.so` with the `jni` feature enabled.

2. Open `android/` in Android Studio (or run `gradle :app:assembleDebug`) and
   deploy to a device on the same LAN as the relay.

## Runtime API

| Kotlin | Rust | Notes |
|---|---|---|
| `Native.start(configJson)` | `Java_..._start` | `{"server":"host:port","name":"...","room":"lobby","key":"optional passphrase"}` → handle (`0` = failure) |
| `Native.poll(handle)` | `Java_..._poll` | JSON array of events, call it every ~250 ms |
| `Native.send(handle, text)` | `Java_..._send` | plain room message |
| `Native.command(handle, json)` | `Java_..._command` | `{"cmd":"join","room":"team"}`, `{"cmd":"key","key":"flag"}`, … |
| `Native.sendFile(handle, path)` | `Java_..._sendFile` | absolute path on the device |
| `Native.stop(handle)` | `Java_..._stop` | shuts the socket down and frees the engine |
| `Native.version()` | `Java_..._version` | e.g. `BLANE 0.2.0` |

Event types: `connected`, `message`, `presence`, `joined`, `parted`, `members`,
`rooms`, `notice`, `typing`, `pong`, `error`, `file_start`, `file_done`,
`file_cancel`, `disconnected`. File chunks are consumed inside the engine and
written to the app's private directory, so the UI only sees the start/finish
events.

## Notes and limits

- The sample blocks nothing on the UI thread: all calls are short, and events
  are drained by a `Handler` timer.
- Rooms with `key` are end-to-end encrypted on the client; the relay only sees
  ciphertext. Use the same passphrase on every device.
- Received files land in the app's files directory (`downloads` field of the
  start config can point elsewhere).
- No Gradle wrapper is committed (binary); Android Studio generates one, or use
  `gradle wrapper` once.
