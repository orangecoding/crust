<p align="center">
  <img src="doc/readme/hero.png" alt="Crust: a small Mac terminal, one key away. A translucent window with three tabs, a git log and a status bar." width="100%">
</p>

<p align="center">
  <a href="https://github.com/orangecoding/crust/releases/latest">Download</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#install">Install</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#when-a-tab-needs-you">Notifications</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#claude-code">Claude Code</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#keys">Keys</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#build-it-yourself">Build</a>
</p>

<p align="center">
  <img src="https://github.com/orangecoding/crust/actions/workflows/release.yml/badge.svg" alt="Release">
  <img src="https://img.shields.io/github/v/release/orangecoding/crust" alt="Latest version">
</p>

Crust is a small terminal for macOS, written in Rust and drawn with Metal. I wanted the few iTerm2 features I actually use, in something that gets by with less than 30 MB of memory.

One key shows the window from anywhere and hides it again. Below your tabs sits a status bar with the load of the machine and the state of the git repository you are in. If a long build is done or Claude Code waits for an answer while you are in another app, Crust tells you.

Split panes, search, profiles and tmux integration are missing on purpose. If you need those, stay with iTerm2, it is very good at them.

## Install

You need a Mac with Apple silicon and macOS 14 or later.

1. Get the zip from the [latest release](https://github.com/orangecoding/crust/releases/latest) and unpack it.
2. Move Crust to your Applications folder.
3. Apple has not notarized the app, so macOS refuses to open it at first. Allow it in System Settings under Privacy & Security, or run this:

```sh
xattr -d com.apple.quarantine /Applications/Crust.app
```

There is no hotkey yet. Open the settings with Cmd+Comma, click the field at the top and press the one you want.

## First start

Crust looks for your existing setup and takes over colors, font and transparency: from the default iTerm2 profile if there is one, otherwise from the default profile of Terminal.app. Later you can import an `.itermcolors` or `.terminal` file in the settings. Whatever your shell sets up itself (prompt, `LS_COLORS` and so on) works as usual, because every tab starts your login shell.

## The hotkey

Any key together with Cmd, Ctrl or Option works. The F keys and the key left of 1 (`^` on a German keyboard) also work alone, but then no other app gets to see that key while Crust is running. It does not need the accessibility permission.

How the window comes and goes is up to you. It can do so without any animation, with a short fade, or like this:

<table>
  <tr>
    <td width="50%"><img src="doc/readme/black-hole.gif" alt="A black hole bends the window and swallows it, then gives it back" width="100%"></td>
    <td width="50%"><img src="doc/readme/explosion.gif" alt="The window bursts into its pixels, then puts itself together again" width="100%"></td>
  </tr>
  <tr>
    <td align="center">Black hole</td>
    <td align="center">Explosion</td>
  </tr>
</table>

Both take 0.9 seconds, which is faster than in these pictures, and a slider in the settings changes that. The picture of the black hole is computed by following light rays around it, so the bent disk, the bright ring and the brighter left side are not painted. The keyboard goes back to the other app right away, not when the show is over. If "Reduce motion" is on in macOS, both become a fade.

If you only ever use the hotkey, you can switch off the Dock icon in the settings. macOS then takes away the menus and the entry in Cmd+Tab too, so Crust puts an icon at the right of the menu bar instead. It brings back the window and leads to the settings and to the version number. All the keys below still work.

## When a tab needs you

<p align="center">
  <img src="doc/readme/needs-you.png" alt="The tab named claude has an orange dot, a notification says that Claude Code needs a permission, and the Dock icon shows a 1" width="100%">
</p>

You start something, switch to the browser and forget about it. Crust calls you back when

- a command that ran for 10 seconds or longer is finished,
- Claude Code wants a permission, has a question or is done with its work,
- a program asks for attention itself, with the terminal bell or a notification sequence (OSC 9, OSC 777 or the [program status protocol](https://www.superlogical.com/rex/docs/build/program-status), OSC 7501).

The tab gets an orange dot, the Dock icon counts the waiting tabs, and if another app is in front you also get a message from macOS. The tab you are looking at stays quiet. None of this needs a hook or a line in your `.zshrc`. macOS asks once whether Crust may send notifications, and the settings have a switch for them.

## Status bar

<p align="center">
  <img src="doc/readme/status-bar.png" alt="The parts of the status bar: processor, memory, network, clock, git branch and the limits of Claude Code" width="100%">
</p>

In a narrow window the graphs go first. You can also switch the whole bar off.

### Git

Inside a repository the status bar shows the branch, without any setup in your shell. It is green if there is nothing to commit, yellow if there is, and red if there are conflicts. The numbers behind it:

| | |
| --- | --- |
| ↓2 ↑1 | commits to pull and to push |
| *1 | stashes |
| ~1 | conflicts |
| +1 | staged files |
| !3 | changed files |
| ?2 | files git does not know yet |

An unfinished merge, rebase or the like is named there, too. A repository can bring settings that make git run programs. Those are ignored here, because it all happens by itself and also in a folder you have just downloaded.

## Claude Code

Two things work here without any setup. Shift+Return starts a new line in Claude Code (and in every other program that knows the kitty keyboard protocol), and Crust hears from Claude Code when it needs you, see above.

The third is the pair of bars at the right end of the status bar: how much of your 5-hour limit and of your weekly limit is used. They turn yellow at 70 % and red at 90 %. Point at them to see when each limit starts over.

- Crust asks the `claude` it finds on your Mac with `/usage`. That costs no tokens, and Crust never touches your login.
- It asks every five minutes while the window is visible, and shortly after Claude Code has finished something.
- You have to be signed in to Claude Code with a Claude plan. With an API key there are no such limits, so there are no bars. The settings tell you what is missing.
- Anthropic calls the format of the answer experimental. If it changes, the bars disappear until I have caught up.

Crust is not started from a shell, so variables from your `.zshrc` such as `CLAUDE_CONFIG_DIR` do not reach it. If `claude` is in an unusual place, enter it in the settings under "Override Claude path".

### Claude Code in a virtual machine

The limits belong to your account, not to a computer. So if you only use Claude Code in a VM or on some other machine, Crust can ask it there over SSH.

Your Mac has to get into that machine with a key, without typing a password. Log in once by hand, otherwise SSH does not know the machine yet. (If it is a Mac, SSH is called "Remote Login" there, in System Settings under General > Sharing, and it is off at first.)

Claude Code has to be signed in over there. On a Mac the keychain can be locked for SSH, and then the login from the desktop is out of reach. Signing in once over SSH helps:

```sh
ssh -t me@my-vm '~/.local/bin/claude auth login'
```

Then save this on your own Mac, for example as `~/claude-vm.sh`:

```sh
#!/bin/zsh
exec ssh -o BatchMode=yes me@my-vm \
  '~/.local/bin/claude' ${(q)@}
```

Replace `me@my-vm`, and the path too if `claude` is somewhere else over there. Make it executable with `chmod +x ~/claude-vm.sh` and enter `~/claude-vm.sh` in the settings under "Override Claude path". The ? next to the field shows the same script and copies it for you.

If no bars appear, run `~/claude-vm.sh -p /usage` in a tab to see what is wrong. While the machine is off, the last numbers stay until their limit starts over.

## Links

Hold Cmd and point at a web address or a file name, and it gets underlined if there is something to open. A click then opens it:

- Web addresses in the browser.
- Text files in the app that belongs to them. If the name is followed by a line number (`src/app.rs:12:5`), Xcode, VS Code and its relatives, Zed, Sublime Text and the JetBrains IDEs jump there.
- Pictures, PDFs and folders the way the Finder would.

File names count from the folder of the tab or from the top of its git repository, and they may contain spaces. Nothing is ever run by a click. Scripts open as text, and apps, disk images and other binaries are only shown in the Finder.

## Code in color

On a Mac, `vi` and `nano` show code in a single color. In Crust they don't, and you have nothing to set up for it.

- vi can do it by itself, Apple just leaves it switched off. Crust switches it on in new tabs. If you have your own `.vimrc` or use Neovim, it keeps out of the way. It does not reach vi on other machines.
- nano cannot do it at all (it is really a program called Pico). So Crust looks at the name of the file and colors what is on the screen, with the colors of your theme. This also works over SSH if there is a Mac on the other side.

In nano it is a good guess and no more. Now and then a page that begins in the middle of a long comment comes out wrong, and it only changes what you see, never the file. If the window is too narrow for the name of the file, there are no colors. The nano from Homebrew has its own, which you switch on in `~/.nanorc`.

You can switch all of this off in the settings.

## Clicking to move the cursor

Click on a letter and the cursor goes there: in nano, in vi and on the command line you are just typing. No setup here either. Crust presses the arrow keys for you, quicker than you can watch, so it cannot do more than those keys could. A click on an old command or on some output does nothing, and dragging still selects text.

Programs that use the mouse themselves get the clicks as before. In nano this works over SSH too, in vi only on your own Mac.

## Dropping files

Drag files or folders from the Finder into the window and their paths appear at the cursor, ready for the shell: spaces, quotes and other special characters are escaped, and several files are separated by spaces. Nothing is run until you press Return.

## After a restart

Crust starts when you log in and waits in the background until you press the hotkey. Without a hotkey it opens its window right away, because there would be no other way to get to it.

The tabs come back in the folders they were in, also after a crash. The programs in them do not, and neither does the old output. A folder that no longer exists becomes your home folder. If you close the last tab yourself, the next start is a fresh one.

Both can be switched off in the settings. If you remove Crust from the login items in System Settings, it stays removed.

## Keys

| Key | |
| --- | --- |
| Cmd+T, Cmd+W | open, close a tab |
| Cmd+1 to Cmd+9 | go to a tab |
| Cmd+Shift+Left, Cmd+Shift+Right | previous, next tab |
| Cmd+Left, Cmd+Right | back, forward by a word |
| Home, End | start, end of the line |
| Shift+Return | new line, in programs that support it |
| Cmd+Backspace | delete the line |
| Cmd+click | open a link or file |
| Cmd+K | clear the buffer |
| Cmd+Plus, Cmd+Minus, Cmd+0 | font size |
| Cmd+Comma | settings |
| Ctrl+Cmd+F | full screen |

Option types characters like `@` and `[` on a German keyboard. It is not a Meta key.

If a program is still running in a tab, Crust asks before it closes the tab. You can switch the question off in the settings. Quitting and closing the whole window still ask.

## Good to know

- Blur and the zoom in the fade use private macOS calls, since there are no public ones. Should Apple remove them, the window is just transparent and only fades.
- Every tab keeps 10,000 lines. Everything more than about a hundred lines above the screen is compressed after a second, so a full tab only adds about 2 MB. Scroll up and it comes back piece by piece. At the very top that is around 35 MB, until you return to the bottom.
- The picture of the window is the largest single piece of memory, so a bigger window needs more. It is given back while the window is hidden, which leaves about 16 MB.
- The black hole needs about 30 MB and the explosion about 50 MB while they play, and nothing afterwards.
- Opening the settings costs about 8 MB, which macOS keeps until you quit.
- The status bar stops measuring while the window is hidden.

## Build it yourself

You need the Xcode command line tools and a current Rust from [rustup](https://rustup.rs) (I use 1.101).

```sh
git clone https://github.com/orangecoding/crust.git
cd crust
./scripts/bundle.sh
cp -R dist/Crust.app /Applications/
```

The tests that need no window run with `cargo test`. Another one starts the real app and operates it. It takes the keyboard for about a minute and a half and needs an unlocked screen, so it only runs if you ask for it:

```sh
CRUST_UI_TEST=/tmp/crust-shots cargo test --test ui
```

## Releases

Raise the version in `Cargo.toml`, run `cargo check` so that `Cargo.lock` follows, write down in [CHANGELOG.md](CHANGELOG.md) what is new, and push to master. GitHub then runs the tests, builds the app and publishes it with the zip. Pushes without a higher version do nothing.

Terminal emulation comes from [alacritty_terminal](https://crates.io/crates/alacritty_terminal).

## License

[Apache-2.0](LICENSE) with two additional conditions:

- Commons Clause: you may not sell the software, or sell a product or service whose value derives entirely or substantially from it. Using Crust at work is fine.
- Attribution and Naming Clause: derivative works must credit the original project "Crust" and its author, and they need written permission to go by a different name.

Because of these conditions Crust is source-available, not OSI open source. Read the full [LICENSE](LICENSE) before you build anything commercial on top of it.

The licenses of the libraries inside the app are collected while it is built. You find them in `Crust.app/Contents/Resources/ThirdPartyLicenses.txt`. If a library comes without its license text, the build stops and says which one.
