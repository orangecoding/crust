# Changelog

What is new in Crust, latest version first. The downloads are on the [releases page](https://github.com/orangecoding/crust/releases).

## 1.3.0 (2026-12-28)

### New

- `vi` and `nano` show code in color, without any setup. In vi, Crust switches on what Apple leaves off, unless you have your own `.vimrc` or use Neovim. In nano, which knows no colors, Crust adds them itself, in more than 20 languages and with the colors of your theme. "Color code in vi and nano" in the settings switches it off.
- A click moves the cursor in nano, in vi and on the command line you are typing.
- "Ask before closing a busy tab" in the settings. Switch it off, and a tab closes right away even if a program is still running in it. Quitting and closing the whole window still ask.
- "About Crust" in the menu of the icon in the menu bar.

### Changed

- The About window says who made Crust.

## 1.2.0 (2026-12-28)

The first public version.

- Tabs in a translucent window that one key shows and hides from anywhere, with a fade, a black hole or an explosion.
- A status bar with the load of the machine, the state of the git repository and the limits of Claude Code.
- Messages when a long command is done, or when Claude Code or another program needs you.
- Cmd+click opens web addresses and files, in many editors at the right line.
- Files dropped into the window arrive as paths.
- Colors, font and transparency come from iTerm2 or Terminal.app.
- The tabs come back after a restart.
