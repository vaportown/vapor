# Try Vapor Apps on Android

Create private apps offline on an ARM64 phone running Android 9 or later. Sign in only when you want to use **Shared spaces**.

Use x86-64 Linux with JDK 17, `kotlinc`, `libjna-java`, Python 3, `curl`, `unzip`, and stable Rust with the `aarch64-linux-android` target. Set `ANDROID_HOME` to an Android SDK with the command-line tools under `cmdline-tools/latest`.

1. Build the preview from the repository root.

   ```sh
   bash scripts/platforms/build-android-apps.sh
   ```

2. Install `target/android/arm64-v8a/vapor-apps-preview-debug.apk` on your development phone. Use the same signing key for updates to keep your private apps. The preview uses the developer signing key with debugging turned off.
3. Open **Vapor Apps preview**. Choose **New app**, enter a name, and tap **Create app**.

Tap **Add item** to enter a title. To give a friend the design, tap **Share**, review it, and choose **Save app file**. Your items stay on the phone.

In long lists, drag the scroll thumb to move quickly. When you return from an item or refresh a space, Apps keeps the same row in view if it still exists.

In a shared post, Apps keeps your place as other posts arrive or you change a favorite. If someone edits the post, Apps shows the revision from the top.

## Share a space

1. Tap **Shared spaces**, choose **Sign in**, approve the code at vapor.town, and return to Apps.
2. Choose **New space**. Enter the space name and the name members will see for you.
3. Ask a friend to open **Shared spaces** and send you **My code**. Tap **Members**, choose **Invite someone**, and enter their code. They can accept in **Shared spaces**.
4. Tap **New post**. Write a post or choose **Use a private item** to copy one. Review the destination, members, and exact fields before tapping **Post**. Future members can read the post.

Open a space with the built-in list or tap **List** to choose an app on your phone. Your layout and favorites stay private. To reuse the layout in an empty space, choose **Members** and tap **Copy setup**.

The preview requests internet access for sign-in and spaces. It stores the device credential encrypted with an Android Keystore key and excludes app data from backups. Signing out leaves your private apps on the phone.
