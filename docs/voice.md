# Speak a prompt

Press F2 on Vapor's screen and speak. The words appear in the prompt, where you can edit them before you start the session. You need a Mac with macOS 26 or later, and Vapor has to run on that Mac.

F2 also works under **Needs you**, in the field of **Other…** and of a question without choices. Enter sends the answer after the last words, and only to the request that you read. In the [rows below a session](notifications.md#answer-in-the-session-that-asks), you type your answer.

For a new prompt, Enter starts the session once the last words are there. What you type or paste until then begins the next prompt. If the recognizer fails, nothing starts, and the words stay in the prompt for you to read.

In a [live session](prompt-history.md), press F2 to dictate a reply. Press Enter to finish dictating. Read the text and make any corrections, then press Enter again to send or queue the reply.

## What listens

Vapor carries a small program called `vapor-voice`. At the first F2 it writes the program to `~/.local/state/vapor/voice`. The program opens the microphone, turns the sound into words with Apple's recognizer on this Mac, and ends when you finish the prompt, press Esc, or close Vapor. It also ends when you switch to another pane or app, after two minutes without a word, and when the Mac sleeps.

`vapor-voice` stores no sound and sends none. Apple's documentation says that its [recognizer](https://developer.apple.com/documentation/speech/dictationtranscriber) uses the same models as dictation on the device, and that it supports no language that needs the network.

`vapor daemon uninstall` removes the program together with the daemon.

## The microphone

macOS asks once whether **Rex Server** may use the microphone, because Vapor runs in a Rex pane. Choose **Allow**, then press F2 again to speak. If you chose **Don't Allow**, open System Settings, choose Privacy & Security, then Microphone, and turn on **Rex Server**. macOS may offer to quit Rex Server. Choose **Later**, because quitting it closes your panes.

## The language

Vapor listens in the first language under System Settings, Language & Region, that Apple's recognizer knows. When your Mac lacks the model for that language, Vapor asks before it downloads it from Apple. The model takes about 600 MB, and macOS shares it with other apps.
