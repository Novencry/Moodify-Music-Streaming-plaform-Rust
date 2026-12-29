# Moodify 3.0.2

## What’s new

- Pitch works for every song, without breaks
- Songs follow each other without a gap
- Downloads page with progress and cover art

## Details

- The Downloads page shows each YouTube song as it downloads, explains failures, and lists everything saved on this device. Spotify downloads appear there once finished.
- A YouTube song’s menu now has “Download”; before, only whole albums and playlists could be saved.
- YouTube songs are saved with their title, artist and cover. Downloaded songs without a cover get one looked up by artist and title on Deezer; the audio files are not changed.
- Audio the player cannot decode is converted to M4A when saved.
- Songs from an interrupted download now appear in the list.
- YouTube tools now update together with Moodify.
- Spotify songs play and download from YouTube when Spotify isn’t connected or can’t deliver them.
- Fullscreen (F11) is a new view: artwork and controls next to large lyrics that fill as they are sung. The controls hide after a few seconds and the display stays on.
- Lyrics now also work for YouTube songs and local files.
- Pitch had no effect on Spotify songs, and was too high and about 9% too fast on others. It now changes in the sound that is playing: at once, without a break or click, and at the right speed. Double-click the slider to reset it.
- Loudnorm also had no effect on Spotify songs; it does now. A change applies to the current song after a moment.
- A song that is already on this device starts exactly where the previous one ends, so live albums and mixes play through.
- When headphones are unplugged or Windows switches to another output, the song carries on there. Before, it stopped without a word.
- Seeking and moving the volume no longer click.
- Crossfades keep an even level, and still fit when the next song loads slowly. Next, Stop and Pause in the middle of one fade both songs out instead of cutting the first one off.
- Loud parts are limited more cleanly, which is easiest to hear with a boosted equalizer. Boosted sound is about 1 dB quieter for it.
- Songs with another sample rate than the sound card are converted more accurately.
- The sleep timer’s “End of track” stops exactly where the song ends. It could miss the end of songs from YouTube and keep playing.
- Canvas, the short looping video some Spotify songs have, is now on by default (Settings, “Canvas in Now Playing”). It plays at its full size and frame rate with correct colors, decoded by the graphics card. It used to be small, choppy and washed out.
- Moodify needs about 40% less processor time while music plays, and far less while it is paused, with the same picture and sound. While other windows hide it completely, it draws only four times a second.
- YouTube search results show their covers.
- YouTube searches with very large results could stall for up to a minute and fail, and downloads could freeze when yt-dlp printed many warnings.
- YouTube downloads no longer flash a console window on Windows.
- App updates also refresh the bundled yt-dlp and ffmpeg, which previously stayed at the version first installed.
- “Install Moodify” in the portable app now copies yt-dlp and ffmpeg too, and is no longer offered in a copy that is already installed.
- The Windows installer shows the correct version and includes license texts.
- The `.deb` no longer conflicts with the distribution’s ffmpeg and yt-dlp packages, and declares its dependencies.
- On Linux and macOS the saved Spotify session is readable only by your user account.

## Downloads

| Platform | Files |
| --- | --- |
| Windows x64 | `Moodify-Setup.exe` (installer) or `Moodify-windows-x64.zip` (portable) |
| Debian / Ubuntu x64 | `moodify_3.0.2_amd64.deb` |
| Other Linux x64 | `Moodify-linux-x64.tar.gz` |

Verify downloads with `SHA256SUMS.txt`. The Windows files are not code-signed, so SmartScreen may warn on first launch.
