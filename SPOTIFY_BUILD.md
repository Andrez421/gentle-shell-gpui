# Gentle Shell — Spotify build

This repository carries Gentle Shell with **Spotify** in the Music panel.

Each user configures their own free Spotify Client ID (Personal app):

1. Open <https://developer.spotify.com/dashboard>, create an app (Web API) and
   add the Redirect URI `http://127.0.0.1:8888/callback`. Copy its Client ID
   (no Client Secret is needed).
2. Install on Linux with your Client ID:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/Andrez421/gentle-shell-spotify/main/install.sh | bash -s -- --client-id YOUR_CLIENT_ID
   ```

   Or open Gentle Shell, click the music button (♪), and paste the Client ID in
   the setup screen; click **Save Client ID**.
3. Keep Spotify Premium open on this computer (or your phone), click
   **Connect Spotify** and accept in the browser.

Installer, privacy notes, step-by-step guide and limits:
<https://github.com/Andrez421/gentle-shell-spotify>.

Gentle Shell is an open-source project by Gentleman Programming
(<https://gentlemanprogramming.com>).
