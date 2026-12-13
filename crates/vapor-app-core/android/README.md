# Try Vapor Apps on Android

Build a debug APK for an ARM64 phone running Android 9 or later. The developer preview opens directly to **Apps** and stores items on the phone.

Use x86-64 Linux with JDK 17, `kotlinc`, `libjna-java`, Python 3, `curl`, `unzip`, and stable Rust with the `aarch64-linux-android` target. Set `ANDROID_HOME` to an Android SDK with the command-line tools under `cmdline-tools/latest`.

1. Build the preview from the repository root.

   ```sh
   bash scripts/platforms/build-android-apps.sh
   ```

2. Install `target/android/arm64-v8a/vapor-apps-preview-debug.apk` on your development phone.
3. Open **Vapor Apps preview**. Choose **New app**, enter a name, and tap **Create app**.

Tap **Add item** to enter a title. To give a friend the design, tap **Share**, review it, and choose **Save app file**. Your items stay on the phone.
