# Dictation

Speak, and Zode writes the words where your cursor is: in an editor, an agent
tab, a terminal or any other text field of a project window. It never presses
Enter, so nothing is sent or run until you do it yourself.

## Dictating

Press `ctrl-alt-shift-v` (`dictation: toggle` in the command palette).

- **Hold** the shortcut to talk and let go to stop. If you let go before Zode has
  started to listen, it does not start.
- **Tap** it to keep listening, and tap it again to stop.
- Press `escape` to drop what you said. Nothing is written.

While it listens, the status bar says so and shows the words as they come, where
the engine gives them as you speak. The text is written when you stop. Click the
status bar item to stop with the mouse. If you have hidden the status bar, a
notification says that Zode is listening instead.

Listening also stops after 5 minutes, and when you move to another window. In
both cases what you said is written.

The text only goes to the field you started in. If another field of the window
has the focus by the time the words are ready, nothing is written and Zode says
so.

The words are written as one line: line breaks, tabs and control characters
become spaces.

## Where your speech goes

The first time, and again whenever it would go somewhere new, Zode tells you
where the sound goes and asks you to agree. Until then the microphone stays
closed. If you were holding the shortcut, hold it again after you have agreed.

The microphone is open only while Zode listens. Sound is kept in memory and is
never saved to a file. Neither the sound nor the text is written to a log.

### macOS speech recognition

On macOS, Zode uses the speech recognition of the system by default. Speech is
turned into text on your Mac when macOS can do that for your language.
Otherwise macOS sends the sound to Apple, and Zode asks first.

macOS asks you to allow the microphone and speech recognition. If you refuse,
allow them later in **System Settings → Privacy & Security**, under
**Microphone** and **Speech Recognition**.

This engine needs the app as you install it. A build run straight from the
source tree cannot ask for speech recognition; use a transcription service
there.

### A transcription service

On Linux and Windows, and on macOS if you choose it, Zode sends the sound to a
service with an OpenAI-compatible transcription API. No model is downloaded and
none comes with Zode. Nothing is sent anywhere until you set the service up:

1. Set the address of the service, up to the version, and the model:

   ```json [settings]
   {
     "dictation": {
       "engine": "service",
       "service_address": "https://api.openai.com/v1",
       "service_model": "whisper-1"
     }
   }
   ```

2. Run `dictation: set api key` from the command palette and paste your key. It
   is saved in the system keychain, never in `settings.json`, and only for the
   address above. Change the address and Zode asks for the key again instead of
   sending the old one.

The address must start with `https://`. A server on your own machine may use
`http://localhost` and needs no key. The sound is sent once, when you stop, so
no words appear while you speak.

## Settings

All of them are in the **Dictation** section of the General page of the Settings
window.

| Setting                     | Default       | Meaning                                                                                            |
| --------------------------- | ------------- | -------------------------------------------------------------------------------------------------- |
| `dictation.engine`          | `"automatic"` | `"automatic"`, `"system"` (macOS only) or `"service"`. Automatic picks the system's on macOS.      |
| `dictation.language`        | `""`          | The language you speak, such as `"vi-VN"`. Empty uses the system's.                                |
| `dictation.microphone`      | `""`          | The microphone's name, as the system shows it. Empty uses the audio input setting, or the default. |
| `dictation.service_address` | `""`          | The address of the transcription service.                                                          |
| `dictation.service_model`   | `"whisper-1"` | The model the service transcribes with.                                                            |

These settings are read from your own settings file only. A project cannot
change where your speech goes.

To use another shortcut, bind `dictation::Toggle` in your
[keymap](./key-bindings.md#user-keymaps).
