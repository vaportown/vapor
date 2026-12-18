# Dictate a prompt in the terminal

On a Mac with Vapor for Mac installed, dictate into the prompt in `vapor tui`. The app transcribes on this Mac. You can correct the words before sending them.

```sh
vapor tui
```

1. In the Sessions view, press **n** to open the prompt.
2. Press **F2**, allow microphone access if prompted, and speak. Look for `● Listening` and a timer.
3. Press **F2** again. The row changes to `▶ Resume F2 · Paused` and Vapor inserts the words into your draft.
4. Edit the draft. Press **Enter** to send it, or **Esc** to close the paused prompt and keep your words for later.

Over SSH, on another operating system, or without the app, `/voice` in the Vapor prompt explains why dictation is unavailable. Space keeps typing spaces.

## Transcribe a meeting in Notes

In a local Mac terminal, open the session’s Notes tab and press **n** for Meeting. Give it a title. Press **F3**, read the question, then press **Enter** to start or **Esc** to cancel. Vapor for Mac transcribes on this Mac. Use a terminal outside SSH and an app version that supports meeting transcription.

While the timer runs, the caption can change. Only confirmed words enter the transcript. Press **F3** or **Esc** to finish and keep those words in the draft. After an interruption, review what was kept. Press **F3** and confirm again to resume. A recording ends after four hours, and the transcript holds up to 1 MiB. You can also type, paste or press **F2** for a two-minute segment.

Press **Ctrl-S** to save, or press **Esc** in the editor and **Ctrl-D** to discard a draft. Saving a meeting leaves the session reply untouched. Personal notes have no recorder.

## Prompt keys

| When you want to | Use |
| --- | --- |
| Start or pause in any mode | Press **F2**. In a terminal that reports key releases, you can also hold it to talk. |
| Dictate while holding Space | Enter `/voice hold`. A tap types a space. |
| Start with a tap on an empty prompt | Enter `/voice tap`. Space starts listening and a second Space pauses it. When there’s text, Space types a space and F2 resumes. |
| Use Space only for typing | Enter `/voice off`. F2 remains available. |
| Return to your last Space mode or switch it off | Enter `/voice`. The setting lasts until you quit. |

## Edit a recording

Typing, **Esc**, and **Ctrl+C** pause a recording and keep the words so far. **Ctrl+Z** removes the most recent dictated passage. **Ctrl+U** clears the entire draft.

**Enter while listening sends the prompt.** Vapor waits for the final words and includes them. Anything you type after Enter starts the next draft. To read the transcription before you send, pause with F2 first.

Each prompt recording lasts at most two minutes. Press F2 to continue with another recording in the same prompt. Vapor accepts up to 64 KiB of dictated text per prompt and tells you when it reaches that limit.

## If the microphone or Space seems unresponsive

- **Starting…** can wait up to a minute for macOS to grant your terminal microphone access. After ten seconds, Vapor suggests checking the permission dialog.
- **Space keeps typing.** Some terminals omit key releases. Vapor looks for the initial repeat delay and four steady repeats before it treats Space as held. If the terminal doesn’t produce that pattern, use F2 or `/voice tap`. Vapor removes the temporary spaces on a hold and restores them if it hears nothing.
- **Listening continues briefly.** While the interface is busy, time spent drawing or loading doesn’t count toward the release delay. Recording can extend up to one second beyond the hold.

Closing the terminal or quitting `vapor tui` during a recording closes the recorder’s input and gives it up to 1.5 seconds to finish and put away its temporary recording. Vapor won’t send the final words.

## How this differs from Claude Code

Check which prompt is open before typing `/voice`. In Vapor’s terminal prompt the Mac app handles transcription. Inside Claude Code, [Claude Code’s dictation service](https://code.claude.com/docs/en/voice-dictation) sends recorded audio to Anthropic for transcription. Once you submit a Vapor draft, the selected agent receives the text.
