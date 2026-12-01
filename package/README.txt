PS5 Remote: play your PS5 on a Windows PC
=========================================

An unofficial PS5 Remote Play client. Not made by or affiliated with Sony.
PlayStation, PS5 and DualSense are trademarks of Sony Interactive Entertainment.

What you need
- A Windows 10 or 11 PC whose graphics card can decode video (most made in the
  last 8 years can).
- Your PS5 on the same home network as the PC. Wired (Ethernet) on both is best.
- A DualSense controller plugged into the PC with a USB cable.

On the PS5, once
- Settings > System > Remote Play > Enable Remote Play: on.
- To let the app wake the PS5 from rest mode: Settings > System > Power Saving >
  Features Available in Rest Mode > Stay Connected to the Internet and
  Enable Turning On PS5 from Network: on.

First launch
1. Unzip this folder somewhere to keep it (for example Documents), then
   double-click "PS5 Remote.exe".
2. Windows may say "Windows protected your PC" because the app isn't signed.
   Click "More info", then "Run anyway".
3. A setup window walks you through two steps: signing in to PSN in your web
   browser (the app uses this to find your account ID, and later to show the
   name and icon of the game you're playing), then typing the number shown in
   the PS5's Settings > System > Remote Play > Link Device.
4. When Windows Firewall asks about ps5-remote, click "Allow": the app can't
   find the PS5 without it. (If you clicked Cancel, run setup again and allow it,
   or allow ps5-remote in Windows Security > Firewall > Allow an app.)
After that, "PS5 Remote.exe" starts playing straight away.

While playing
- F11 or double-click: full screen (Esc leaves it).
- T: tearing on/off (a little less delay; may show tear lines).
- S: show or hide fps, bandwidth and ping.
- Close the window to stop.

Better picture
- Install "HEVC Video Extensions" from the Microsoft Store: the app then uses
  H.265, which looks better at the same bandwidth. Without it, it uses H.264.
- NVIDIA RTX graphics cards: turn on RTX Video Super Resolution in the NVIDIA
  app (System > Video) to sharpen the upscaled picture in full screen.

Your data
Your PSN sign-in and the keys from linking your PS5 are saved only on your PC,
in %APPDATA%\ps5-remote. Delete that folder to sign out and unlink this PC; the
next launch runs setup again. The PSN sign-in uses the same unofficial PSN
interface other open-source PlayStation tools use.

Source code and license
The source code is in source.zip. This program is free software under the GNU
Affero General Public License version 3 (see LICENSE). Its PS5 protocol code is
ported from chiaki-ng (https://github.com/streetpea/chiaki-ng).
