# Voice in the terminal prompt

`vapor tui` takes dictation in its prompt through Vapor for Mac. Speech becomes text on this Mac: the app's recorder turns it into words, and the words go into the prompt each time listening pauses. Nothing is sent until you press Enter.

## Keys

- **F2** works in every mode. Press it to listen, and press it again to pause. Where the terminal reports key releases, holding F2 is push-to-talk.
- **`/voice hold`** lets you hold Space to talk. A short press still types a space. When the terminal reports no key releases, Vapor recognizes a hold by the steady rate of the key's own repeats, and it removes the spaces that hold typed. If it heard nothing, the spaces come back. If a terminal never shows a steady repeat, Space keeps typing, and Vapor says once that F2 or `/voice tap` works there.
- **`/voice tap`** starts listening with Space on an empty prompt, and the next Space pauses. When the prompt has text, Space types a space and F2 continues dictating.
- **`/voice off`** turns Space back into an ordinary key. `/voice` alone switches voice on in the last mode, or off. The setting lasts until you quit.

While listening, the row under the prompt shows `● Listening 0:42`. When listening pauses, it shows `▶ Resume F2 · Paused 0:42`. Typing, Escape, and Ctrl-C pause and keep the words heard so far. Enter while listening waits for the last words, puts them in, and then sends. Anything typed after that Enter waits in the next prompt. One Ctrl-Z removes the most recent dictated words. Escape on a paused draft that holds dictated words closes the prompt and keeps the draft for when it opens again. Each recording stops after two minutes. F2 continues it with a new piece.

Voice needs Vapor for Mac on the same computer. Over SSH, on other systems, or without the app, `/voice` says why in one line and Space types as usual.

## How this differs from Claude Code

Claude Code has its own `/voice` command. Its documentation says that "Voice dictation streams your recorded audio to Anthropic's servers for transcription" ([Claude Code voice dictation](https://code.claude.com/docs/en/voice-dictation)). Vapor's prompt transcribes on this Mac instead. In Vapor, Escape pauses and keeps your words, and a draft with dictated words stays when the prompt closes.
