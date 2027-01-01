# Changelog

What is new in Crust, latest version first. The downloads are on the [releases page](https://github.com/orangecoding/crust/releases).

## 2.7.0 (2027-01-01)

This time the whole source was read from top to bottom, and this is what turned up. There is nothing new to learn. Most of it you will only notice because something no longer goes wrong.

### Security

- A prepared git repository could start a program on your Mac as soon as a tab was in its folder. Crust now asks git in a way that leaves such settings out.
- An update is only installed if it is exactly the app that was checked. Before, a link inside the download could lead past the check. Installed versions still update with the old code this one time, so it counts from the update after this one.
- Prepared output can no longer crash Crust.
- Crust blacks out more before it asks the AI: passwords in options, `.netrc`, XML and connection strings, and Kubernetes Secrets that stand on one line or are only partly in view. A secret also stays hidden if the line that gave it away was cut off.
- If "Folder and branch" is off, the AI really gets neither. Claude Code used to add the folder, the branch and the last commits by itself. It now runs in an empty folder then, and the same goes for tabs on a server or in a pod.
- The label "only reads" was wrong for a number of commands, for example `git remote -v remove origin`, `git clean -fd -e -n` or `systemctl -o cat restart nginx`. If Crust doesn't know an option, it now says that the command may change something.
- The token for Home Assistant is not sent along if the address leads on to another server. And a network where your internal address only works through a VPN no longer counts as your home.

### Changed

- Crust also asks before it ends a script, a pipeline, `top` or `sudo`, and before you quit while Home Assistant has not answered yet.
- If you are in vim on a server, a suggested command goes to the clipboard and Crust tells you so. It used to end up in the text. In tmux and screen it is still typed for you, as long as Crust recognizes their status line.
- On a server or in a pod there are no file links and no branch any more. They belonged to your Mac.
- After you set another `KUBECONFIG` in a tab, the status bar shows no cluster until the next program confirms the new one. An `export` used to leave the old cluster there.
- Cmd+click on a pod takes the cluster the list is from, even if you have switched since. That is why the commands are longer now and say `--context` and `-n`.
- Cmd+Shift+K clears what is above in programs like Claude Code and no longer sends them anything. At a password prompt it leaves alone what you have typed.
- "I Am at Home" in the settings counts for the next sentence right away. If you add the external address while you are away, press it once when you are back.

### Fixed: crashes and freezes

- Scrolling up while a program only scrolls a part of the screen.
- Copying a rectangular selection that is empty at the right edge.
- Making the window smaller right after a click that moves the cursor.
- An answer of the AI with an empty piece of code in it.
- Cmd+F with Chinese or Japanese characters or emoji at the end of a line.
- A folder on a network drive that is gone. It also no longer takes the branch away from all other tabs.
- A flood of bells or titles, a locked keychain, and a `KUBECONFIG` that isn't a regular file.

### Fixed: terminal

- `~`, `´`, `` ` `` and the other dead keys work in Claude Code.
- Shift+Return keeps working in programs that run for a long time.
- A tab closes even if its shell ends while input is still waiting. If you close one while a script is running, no shell stays behind.
- The offer to reconnect no longer lands behind something you have already typed.
- Search finds letters with accents no matter how they are stored. It marks matches below the visible part, and it stays where it is while new output comes in.
- A click no longer accepts the grey suggestion of zsh.
- A program that sets its own background color gets it.
- You can drag a selection beyond the top, also while a line is open below.
- The text has the right size from the start on screens without Retina.

### Fixed: tabs and windows

- A tab that ends in the background no longer takes the keyboard away from what you are typing in.
- With many tabs, a click selects a tab again instead of closing it.
- Cmd+W doesn't close a tab you cannot see.
- Cmd+Shift+T also brings back the tabs of a window you have closed.
- Cmd+T, Cmd+Shift+T and Cmd+1 to Cmd+9 work while the settings are in front.
- Cmd+N and Cmd+C work with Russian, Greek and Hebrew keyboards.
- Output goes on while Crust asks whether it may restart.

### Fixed: questions to the AI

- Follow-up questions work after the folder of the tab was deleted, and if the AI has forgotten the conversation, a new one begins instead of an error.
- Code inside a list no longer swallows the rest of the answer.
- The AI gets the output of your last command. If an older one began the same way, it could be the output of that one.
- Cmd+C no longer empties the clipboard if there is no answer to copy.
- Calling off a question with Esc brings back the last answer and what you had typed.
- Commands over several lines have the right colors and the right label.
- Commands with invisible characters in them are not offered.

### Fixed: status bar

- The branch is only green if git says that there is nothing to commit. Git LFS from Homebrew is found.
- During a rebase without a branch you see the commit and not the word `detached`. Repositories with the newer reftable format show their branch.
- Clusters like `milano-prod` are marked as production.
- `kubectl` may take its time to sign in. Crust no longer starts it again every minute.
- The pods list shows the actual error, and it says when the cluster doesn't answer or you are signed out.
- The port of a dev server is also found if hundreds of programs are running.
- Once a limit had started over, Crust could ask for the limits every 30 seconds. Now it is every five minutes again.

### Fixed: settings, Home Assistant and updates

- If the font of your old terminal cannot be used, you get Menlo in the same size. Before, it could be a font that isn't made for a terminal.
- Light profiles from iTerm2 and Terminal.app are readable. If you already have one, import it again.
- "Start at login" shows what macOS really does.
- A damaged theme no longer resets all the other settings.
- A mistyped address of Home Assistant stays in the field, so you can correct it.
- Crust tells a locked keychain from a wrong token, and an error of Home Assistant has a name now.
- If the installation in the terminal fails halfway, the version you had stays.

## 2.6.1 (2026-12-30)

### Changed

- The answers behind Cmd+K are as short as the question allows. If you ask for a command, you get the command and nothing else. "What is going on here?" gets you the cause in one sentence and the command that helps. If you want to know more, ask for an explanation.
- A command that could destroy something you don't expect has a short warning above it.
- Commands and code in the answers have colors now, the same as in nano. The question is grey, so the answer stands out.

### Fixed

- Building Crust yourself also works with the Rust from Homebrew. It comes without the text of its license, and the build stopped because of that.

## 2.6.0 (2026-12-30)

### New

- Two addresses for Home Assistant, an internal and an external one. At home Crust uses the internal one, everywhere else the external one, and it recognizes your network by its router. If the internal address doesn't answer, it takes the external one. One address is still enough, and the one you have stays as the internal one.
- A mark next to each address in the settings shows whether the connection works. Point at it to see why not.

### Changed

- With both addresses, the internal one is never tried in a network Crust doesn't know. Somebody else could have that address there, and would get your token. "I Am at Home" in the settings tells Crust that a network is yours.

## 2.5.0 (2026-12-30)

### New

- Crust updates itself. The window with the news now has the button "Install and Restart": it loads the new version, checks that it comes from the same place as the one you have, puts it in its place and starts again. Your tabs come back, and nothing happens unless you press it. Coming from 2.4.0 or older you still have to get this version yourself, one last time.
- One line in a terminal installs Crust, and macOS has nothing to complain about: `curl -fsSL https://raw.githubusercontent.com/orangecoding/crust/master/install.sh | sh`. It also brings an older version up to date.

### Changed

- Releases are signed with a certificate of their own. Until now every version was another app for macOS, from now on they are all the same one. This time macOS may ask again for permissions you have already given.

## 2.4.0 (2026-12-30)

### New

- Search with Cmd+F, through everything the tab still has. The matches in view are marked and counted, Return goes up and Shift+Return down. Cmd+G and Cmd+Shift+G do the same without the line. Capital letters only matter if you type one.
- Conversations with Claude Code survive a restart. The tab comes back with `claude --resume` and the right number at the prompt, and Return goes on with it. It is the same for a tab you bring back with Cmd+Shift+T.
- While a program asks for a password, no other program can read along on the keyboard. Crust uses the secure input of macOS for that, only for those few seconds and only while the terminal has the keyboard.

## 2.3.1 (2026-12-30)

### Fixed

- If the assistant of Home Assistant gives up on a sentence, for example with "Potential policy violation detected", Crust shows that in red as an error. Before, it looked like a normal answer. The next sentence then begins a new conversation, because in the old one the assistant often refused everything after that. The sentence is back in the field and is not sent again by itself, since the device may already have been switched.
- The window no longer opens below the visible part of the screen. That could happen if macOS does not count the main screen from zero, as seen on a virtual one.

## 2.3.0 (2026-12-29)

### New

- A short tour at the very first start. It shows the questions to the AI, Home Assistant, the pods and the git branch, each at its place in the window, and how to set them up. It uses examples, so nothing is sent and nothing runs. At the end you can pick a hotkey. Esc ends it, and "Show Tour" in the menu "Crust" brings it back.

### Changed

- A new installation begins with an opacity of 80 % and a blur of 45, which is easier to read over a busy desktop. If Crust finds a profile of iTerm2 or Terminal.app, it still takes over the transparency from there. Your own settings stay as they are.

## 2.2.0 (2026-12-29)

### New

- A click on the Kubernetes context in the status bar lists the pods in that namespace: status, ready containers, restarts and age, broken ones first. Type to filter. "Show logs" follows the logs in the terminal, "Show config" shows the YAML of the pod in the same place. If the tab is busy, the logs go to a new one.
- For this list Crust calls your `kubectl` or `oc` itself, only to read and only while the list is open. Before, it never did. If the cluster does not answer or you are not signed in, the list says so, with the words of `kubectl`.

![The pods of the namespace payments below the terminal, the broken ones first, with the buttons Show config and Show logs on the chosen one](https://raw.githubusercontent.com/orangecoding/crust/v2.2.0/doc/readme/pods.png)

## 2.1.0 (2026-12-29)

### New

- Cmd+H talks to Home Assistant. A line with the prompt `>>> HomeAssistant >` opens below the terminal, you type a sentence, and the answer appears as text. It goes to the assistant you have marked as preferred there. Every tab has its own conversation, Cmd+N begins a new one. It needs the address and a token, both under "Home Assistant" in the settings. Your devices have to be exposed to that assistant, and "How to configure" there shows with pictures how to do it. Only your sentence is sent, nothing from the terminal.

### Changed

- Once Home Assistant is set up, Cmd+H no longer hides Crust. "Hide Crust" stays in the menu, without a key.

## 2.0.1 (2026-12-29)

### Fixed

- Dragging a tab moves only the tab. Before, macOS could take hold of the whole window at the same time.
- A drag that begins a little crooked still moves the tab. To move the window by a tab, pull it clearly up or down.
- The × and the highlight stay with the tab you are dragging and no longer end up on another one.

## 2.0.0 (2026-12-28)

### New

- Cmd+K asks Claude Code or Codex about what is in the terminal. Return alone asks what is going on. A command in the answer goes to the prompt, with a label that says whether it only reads. You press Return to run it, and the AI sees nothing of the output unless you press Cmd+K and ask again. Cmd+N begins a new chat, and Cmd+Return goes on in Claude Code itself. It uses the login you already have there, and Crust blacks out passwords and keys before anything is sent.
- Crust tells you when there is a new version, and what is new in it. It looks four times a day and installs nothing by itself. "Look for new versions" in the settings switches it off.
- Tabs can be dragged to another place, and a double click gives them a name. Cmd+Shift+T brings back the one you closed last.
- Cmd+T in a tab with an SSH connection opens another one on the same server. If a connection breaks, Return is enough to get back.
- The port of a dev server appears in its tab, for example `:3000`. A click opens it in the browser.
- The status bar can show the limits of Codex instead of those of Claude Code.
- The status bar shows the Kubernetes context and namespace, in red if it looks like production. "With the Kubernetes context and namespace" in the settings switches it off.
- If a `kubectl port-forward`, `logs -f` or `exec` breaks off, Return is enough to start it again.
- Cmd+click on a pod in a list offers its logs, its description and a shell. The command goes to the prompt and nothing runs by itself.

### Changed

- Cmd+Shift+K clears the buffer now, because Cmd+K asks. If you choose "None" under AI in the settings, Cmd+K clears it like before.
- The settings are smaller and have four tabs: General, Window, Appearance and AI. The questions and the limits belong to one agent, which you choose under AI.
- With several tabs, dragging one sideways moves the tab and no longer the window. Drag it up or down for that, or take the status bar.
- After a restart the tabs also have their names back, and those with a connection to a server or a pod have the command for it at the prompt.

## 1.3.0 (2026-12-28)

### New

- `vi` and `nano` show code in color, without any setup. In vi, Crust switches on what Apple leaves off, unless you have your own `.vimrc` or use Neovim. In nano, which knows no colors, Crust adds them itself, in more than 20 languages and with the colors of your theme. "Color code in vi and nano" in the settings switches it off.
- A click moves the cursor in nano, in vi and on the command line you are typing.
- "Ask before closing a busy tab" in the settings. Switch it off, and a tab closes right away even if a program is still running in it. Quitting and closing the whole window still ask.
- "About Crust" in the menu of the icon in the menu bar.

### Changed

- The About window says who made Crust.

## 1.2.0 (2026-12-26)

The first public version.

- Tabs in a translucent window that one key shows and hides from anywhere, with a fade, a black hole or an explosion.
- A status bar with the load of the machine, the state of the git repository and the limits of Claude Code.
- Messages when a long command is done, or when Claude Code or another program needs you.
- Cmd+click opens web addresses and files, in many editors at the right line.
- Files dropped into the window arrive as paths.
- Colors, font and transparency come from iTerm2 or Terminal.app.
- The tabs come back after a restart.
