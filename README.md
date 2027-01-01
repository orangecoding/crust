<p align="center">
  <img src="doc/readme/hero.png" alt="Crust: a small Mac terminal you can ask why. A program has crashed in a translucent window, and below it Claude Code explains why and shows the line to change." width="100%">
</p>

<p align="center">
  <a href="https://github.com/orangecoding/crust/releases/latest">Download</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#ask-the-terminal">Ask</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#install">Install</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#when-a-tab-needs-you">Notifications</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#tabs">Tabs</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#claude-code">Claude Code</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#keys">Keys</a>&nbsp;&nbsp;|&nbsp;&nbsp;
  <a href="#build-it-yourself">Build</a>
</p>

<p align="center">
  <img src="https://img.shields.io/github/v/release/orangecoding/crust" alt="Latest version">
</p>

Crust is a small terminal for macOS, written in Rust and drawn with Metal. I wanted the few iTerm2 features I actually use, in something that gets by with less than 30 MB of memory.

One key shows the window from anywhere and hides it again. Another one asks Claude Code or Codex about what is on the screen, and the answer comes with a command you can run. Below your tabs sits a status bar with the load of the machine and the state of the git repository you are in. If a long build is done or Claude Code waits for an answer while you are in another app, Crust tells you.

Split panes, profiles and tmux integration are missing on purpose. If you need those, stay with iTerm2, it is very good at them.

## Ask the terminal

<p align="center">
  <img src="doc/readme/ask.gif" alt="Cmd+K opens a line below a list of pods. Return asks what is going on, the answer suggests a command, Return puts it at the prompt, Return runs it, and Cmd+K asks about its output, which leads to the cause" width="100%">
</p>

Something went wrong and you would like to know why. Press Cmd+K, then Return. That is all, you don't have to copy anything or explain where you are. The question is "What is going on here?" unless you type a better one, and Crust sends along what the last command printed. If you have selected something, it is about that.

The answer appears below the terminal. If there is a command in it, a label says whether it only reads or changes something. Crust decides that by a fixed list and doesn't ask the AI for its opinion. Return puts the command at the prompt, and there it waits. Nothing ever runs by itself: you press Return once more, or change the command first, or leave it. What comes out stays in the terminal. The AI doesn't get to see it unless you ask again.

For that, press Cmd+K once more. The conversation is still there, and Return alone asks what the output tells you. Often that is the answer that counts. Every tab has its own conversation. It stays when you close the line with Esc, and Cmd+N clears it and begins a new one.

When it gets bigger than that, Cmd+Return opens the same conversation in Claude Code itself, with all of its tools. Until then it has none. It cannot open files or run anything, it knows what Crust has sent and the little that is listed below.

There is no account to set up and no key to enter. Crust uses the Claude Code or the Codex that is already on your Mac and signed in. The questions count toward your limits there, like any other.

### What is sent

- Your question and the output of the last command. Without one it is the screen, and of a long output the beginning and the end.
- The folder, the git branch and the Kubernetes context.
- On a server or in a pod, its name instead.

Claude Code adds a few things by itself: the date, your shell, the version of macOS, and the whole path of the folder it runs in, with your user name if that is below your home folder. Codex does much the same, and it also reads an `AGENTS.md` in that folder. So they only run in the folder of the tab if you send it along with the first question. If you leave it out, or if the tab is on a server or in a pod, they run in an empty folder that every Mac has, and the name of yours stays here. A conversation keeps the folder it began in, also when it goes on in Claude Code itself.

Nothing leaves your Mac before you ask. Crust blacks out passwords, tokens and private keys first. It knows them by their names and by their form, and in doubt it takes out too much. Still, no program recognizes every secret. The small labels below the question show what belongs to it: click one to read the whole text and to leave out parts of it. If you want to see it every time, there is a switch for that in the settings under AI. And while a program asks for a password, Crust doesn't even look.

In the same place you choose between Claude Code, Codex and none at all. Without one, Cmd+K clears the buffer.

## Home Assistant

If you run [Home Assistant](https://www.home-assistant.io), you can talk to it from here. Press Cmd+H, type a sentence, press Return:

```
>>> HomeAssistant > turn off the light in the office
The light in the office is off.
>>> HomeAssistant > and in the hall?
It is still on there.
```

The sentence goes to the assistant you have marked as preferred under "Voice assistants" in Home Assistant, so it can do whatever your voice assistant can. Here you type, and the answer is text. Nothing listens and nothing speaks.

The line sits below the terminal, like the one for questions. It works while a build is running, and the shell doesn't notice any of it. Every tab has its own conversation. Arrow up brings back earlier sentences, Cmd+N begins a new conversation, and Esc closes the line. After five quiet minutes Home Assistant itself forgets what you were talking about, so say the whole thing again then.

If the assistant gives up on a sentence, you see the reason in red, and the next sentence begins a new conversation. In the old one it would often refuse everything else as well. Crust doesn't send the sentence again by itself, because the light may already be on. It is back in the field, and Return sends it.

Esc while you wait only ends the waiting. What Home Assistant has begun, it finishes.

To set it up, go to "Home Assistant" in the settings and enter the address, for example `homeassistant.local:8123`. "Create…" opens the page on which Home Assistant makes tokens, they are at the very bottom. Paste yours into the last field, and the text below tells you whether it works. macOS may ask whether Crust can use your local network. It has to, or it never gets to the server.

There are two fields for the address, and one of them is enough. The internal address is the one that only works at home. The external one works from everywhere, for example `https://home.example.org`, and Crust takes `https://` if you leave that out. The mark next to each field shows whether Crust gets through and whether the token is good there. Point at it to read more.

With both, Crust picks the right one for every sentence. Once the internal address has worked, it remembers the router of that network, and from then on it only uses the internal address there. That it works through a VPN doesn't count, because without the VPN you are in somebody else's network. If the internal address doesn't answer within two seconds, it takes the external one. In any other network it goes straight to the external one and never even tries the internal address, because there it could belong to somebody else, who would get your token. If you are at home and Crust doesn't know it, say with a new router or because you have added the external address somewhere else, press "I Am at Home" in the settings.

Home Assistant also needs an assistant, and your devices have to be exposed to it, otherwise it doesn't know them. The assistant is usually there already. "How to configure" at the top explains both with pictures, and its buttons open the right pages of your server.

Until all of that is done, Cmd+H hides Crust like any other app. After that you find "Hide Crust" only in the menu.

What you type is sent, and nothing from the terminal. If the connection breaks off, Crust doesn't send the sentence again by itself, since nobody knows whether the light has already been switched.

The token is in your keychain. Other programs you run can read it there too. With an address that begins with `http://`, it goes through the network unencrypted. Most people do that at home, but use `https://` for the external address.

## Install

You need a Mac with Apple silicon and macOS 14 or later.

You need a terminal once more, for this line:

```sh
curl -fsSL https://raw.githubusercontent.com/orangecoding/crust/master/install.sh | sh
```

It gets the latest release, checks its signature, puts Crust into your Applications folder and opens it. It asks for no password. If you want to know what you are running there, [install.sh](install.sh) is short.

You can also do it by hand. Get the zip from the [latest release](https://github.com/orangecoding/crust/releases/latest), unpack it and move Crust to your Applications folder. Apple has not notarized the app (that costs money every year), so macOS refuses to open it at first if it comes from the browser. Allow it in System Settings under Privacy & Security, or run `xattr -d com.apple.quarantine /Applications/Crust.app`.

There is no hotkey yet. The tour at the first start asks for one at the end. If you skip that, open the settings with Cmd+Comma, click the field at the top of "Window" and press the one you want.

## First start

A short tour shows what is where: the questions, Home Assistant, the pods and the git branch, and how to set up the first two. What you see there are examples, nothing is sent and nothing runs. It comes once, and Esc ends it. To see it again, choose "Show Tour" in the menu "Crust", or in the one of the icon in the menu bar if you have switched off the Dock icon.

Crust looks for your existing setup and takes over colors, font and transparency: from the default iTerm2 profile if there is one, otherwise from the default profile of Terminal.app. (Terminal keeps the font of most of its own profiles to itself. You get Menlo then, in the same size.) Later you can import an `.itermcolors` or `.terminal` file in the settings. Whatever your shell sets up itself (prompt, `LS_COLORS` and so on) works as usual, because every tab starts your login shell.

## The hotkey

Any key together with Cmd, Ctrl or Option works. The F keys and the key left of 1 (`^` on a German keyboard) also work alone, but then no other app gets to see that key while Crust is running. It does not need the accessibility permission.

How the window comes and goes is up to you. It can do so without any animation, with a short fade, or with a bit of a show: a black hole bends the window and swallows it, or it bursts into its pixels and puts itself together again. Both take 0.9 seconds, and a slider in the settings changes that. The picture of the black hole is computed by following light rays around it, so the bent disk, the bright ring and the brighter left side are not painted. The keyboard goes back to the other app right away, not when the show is over. If "Reduce motion" is on in macOS, both become a fade.

If you only ever use the hotkey, you can switch off the Dock icon in the settings. macOS then takes away the menus and the entry in Cmd+Tab too, so Crust puts an icon at the right of the menu bar instead. It brings back the window and leads to the settings, the tour and the version number. All the keys below still work.

## Tabs

Drag a tab to put it somewhere else, and double click it to give it a name. The name stays until you clear it. If you close a tab too early, Cmd+Shift+T brings it back with its name, its folder and its place. The programs in it are gone, though, except for what waits at the prompt: a [connection](#servers) or a conversation with [Claude Code](#claude-code).

With several tabs there is hardly any free space left in their row. To move the window, drag a tab up or down, or take the status bar.

### Search

Cmd+F opens a line below the terminal. Type, and the last place where the text appears is selected. All the others in view are marked too, and the line counts them. Return goes further up and Shift+Return back down, or take the arrow keys. Esc closes the line and leaves the match selected. Cmd+G and Cmd+Shift+G go on without the line.

It goes through everything the tab still has, which is up to 10,000 lines. Capital letters only matter if you type one.

### Servers

A tab that is connected over SSH knows where it is. Cmd+T opens the next tab on the same server, with the same options. (Port forwardings are left out, the first tab already has those.)

If a connection breaks, because the train went into a tunnel or the server restarts, Crust puts the same `ssh` command back at the prompt. Press Return and you are there again, or just type something else. After a normal `exit` nothing happens. Reopened tabs, and the ones that come back after a restart, wait for that Return as well.

This is about the `ssh` you type yourself. A script that calls it, or mosh, is not recognized.

### Passwords

While a program in the tab asks for a password, no other program on your Mac can read along on the keyboard. macOS calls that secure input, and Crust switches it on and off by itself. It is only on while the terminal has the keyboard, so a text expander or the like stops working for exactly those few seconds.

### Web servers

Start a dev server and its port appears in the tab, for example `:3000`. A click opens it in the browser, and with several ports you get to choose.

Crust looks for programs of the tab that wait for connections, so it does not matter which language or framework it is. It cannot see what runs in Docker or on another machine. Ports from 49152 up are left out, because programs pick those at random for themselves.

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

Inside a repository the status bar shows the branch, without any setup in your shell. It is green if there is nothing to commit, yellow if there is, and red if there are conflicts. If git cannot say, for example because the repository belongs to another user, it has the color of the text and no numbers. In a tab that is on a server or in a pod there is no branch, because the one of this Mac would be the wrong one. The numbers behind it:

| | |
| --- | --- |
| ↓2 ↑1 | commits to pull and to push |
| *1 | stashes |
| ~1 | conflicts |
| +1 | staged files |
| !3 | changed files |
| ?2 | files git does not know yet |

An unfinished merge, rebase or the like is named there, too. A repository can bring settings that make git run programs. Those are ignored here, because it all happens by itself and also in a folder you have just downloaded.

## Kubernetes

The status bar shows the context and the namespace the next `kubectl` would use. It turns red if one of the names, or that of the cluster, looks like production: `prod`, `prd` or `live`, but not `non-prod` or `preprod`. Point at it for the full names. In a tab that is connected over SSH there is nothing, because the server has its own idea of that.

Crust reads this from the files `kubectl` uses. If a tab has its own `KUBECONFIG`, Crust finds out from the next program you run in it. When your shell sets it at the start, a new tab shows nothing until then, rather than the wrong cluster. The same goes for a tab after you have set another one there.

Click on it and a list opens above the status bar: the pods in that namespace, with their status, how many containers are ready, the restarts and the age. What is broken comes first, and pods of finished jobs are left out. It keeps itself up to date every few seconds. Type to filter it, choose with the mouse or with the arrow keys.

- **Show logs** (Return, or a double click) runs `kubectl logs -f --tail=100` for that pod in the terminal, right away, with the context and the namespace of the list. If something is running in the tab, or you have begun to type there, the logs go to a new tab.
- **Show config** (Cmd+Return) shows its YAML in the same place. Cmd+C copies all of it, Escape leads back to the list.

For the list and the config, Crust calls your `kubectl` (or `oc`) in the background, and only ever with `get`. It asks your login shell once where that is and which variables the sign-in may need, because Crust itself is not started from a shell. As long as the list is closed, nothing is asked.

If a `port-forward`, a `logs -f` or a shell in a pod breaks off, the same command is back at the prompt and Return starts it again, just like with SSH. If you end it with Ctrl+C or `exit`, it stays that way. Commands with a pipe or a `>` are left alone, and so is `logs -f` when the pod simply ends, because it says nothing then.

Hold Cmd and click on a pod in the output of `kubectl get pods`, or on something like `pod/web-1`, and choose between its logs, its description and a shell. The command goes to the prompt with the namespace and context of the list, and it is yours to run or to change. If the tab is busy, it goes to a new one. When Crust cannot tell for sure which namespace or cluster the list was from, for instance with `-n $NS` or inside tmux, there is no menu.

You can switch off the part in the status bar in the settings, and the list with it. All of this knows `kubectl`, `kubecolor` and `oc`, also behind an alias, but not k9s.

## Claude Code

Cmd+K asks it about what is in the terminal, see [above](#ask-the-terminal). A few more things work without any setup. Shift+Return starts a new line in Claude Code (and in every other program that knows the kitty keyboard protocol), and Crust hears from Claude Code when it needs you, see above.

A conversation survives a restart of Crust. The tab comes back in its folder with `claude --resume` and the right number at the prompt, and Return goes on with it. The same happens if you close the tab too early and bring it back with Cmd+Shift+T. Once you have left Claude Code yourself, nothing is offered. Crust learns the number from the notes Claude Code keeps in `~/.claude` about what is running. Anthropic does not document them, so if they change one day, the tab comes back with an empty prompt, as it did before. This works on your own Mac, not over SSH, and not with Codex.

Then there is the pair of bars at the right end of the status bar: how much of your 5-hour limit and of your weekly limit is used. They turn yellow at 70 % and red at 90 %. Point at them to see when each limit starts over.

- Crust asks the `claude` it finds on your Mac with `/usage`. That costs no tokens, and Crust never touches your login.
- It asks every five minutes while the window is visible, and shortly after Claude Code has finished something.
- You have to be signed in to Claude Code with a Claude plan. With an API key there are no such limits, so there are no bars. The settings tell you what is missing.
- Anthropic calls the format of the answer experimental. If it changes, the bars disappear until I have caught up.

Crust is not started from a shell, so variables from your `.zshrc` such as `CLAUDE_CONFIG_DIR` do not reach it. If `claude` is in an unusual place, enter it in the settings under AI, next to "Program".

### Codex instead

If you use Codex, select it in the settings under AI. It then answers your questions, and the bars belong to your ChatGPT plan. Everything above works the same way: Crust asks the `codex` on your Mac, that costs nothing, and you have to be signed in with the plan and not with an API key. How long the limits last depends on the plan, so the labels come from Codex.

### Claude Code in a virtual machine

Your account and its limits don't belong to one computer. So if you only use Claude Code in a VM or on some other machine, Crust can ask it there over SSH, for the bars as well as for your questions.

Your Mac has to get into that machine with a key, without typing a password. Log in once by hand, otherwise SSH does not know the machine yet. (If it is a Mac, SSH is called "Remote Login" there, in System Settings under General > Sharing, and it is off at first.)

Claude Code has to be signed in over there. On a Mac the keychain can be locked for SSH, and then the login from the desktop is out of reach. Signing in once over SSH helps:

```sh
ssh -t me@my-vm '~/.local/bin/claude auth login'
```

Then save this on your own Mac, for example as `~/claude-vm.sh`:

```sh
#!/bin/zsh
[[ -t 0 ]] && tty=-t
exec ssh $tty -o BatchMode=yes me@my-vm \
  '~/.local/bin/claude' ${(q)@}
```

Replace `me@my-vm`, and the path too if `claude` is somewhere else over there. Make it executable with `chmod +x ~/claude-vm.sh` and enter `~/claude-vm.sh` in the settings under AI, next to "Program". The ? next to the field shows the same script and copies it for you. With Codex selected, it is the one for Codex.

If no bars appear, run `~/claude-vm.sh -p /usage` in a tab to see what is wrong. While the machine is off, the last numbers stay until their limit starts over.

## Links

Hold Cmd and point at a web address or a file name, and it gets underlined if there is something to open. A click then opens it:

- Web addresses in the browser.
- Text files in the app that belongs to them. If the name is followed by a line number (`src/app.rs:12:5`), Xcode, VS Code and its relatives, Zed, Sublime Text and the JetBrains IDEs jump there.
- Pictures, PDFs and folders the way the Finder would.

File names count from the folder of the tab or from the top of its git repository, and they may contain spaces. On a server or in a pod they are no links, because the files are not on this Mac. Nothing is ever run by a click. Scripts open as text, and apps, disk images and other binaries are only shown in the Finder.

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

The tabs come back with their names and in the folders they were in, also after a crash. The programs in them do not, and neither does the old output. (Connections and conversations with [Claude Code](#claude-code) are one Return away, though.) A folder that no longer exists becomes your home folder. If you close the last tab yourself, the next start is a fresh one.

Both can be switched off in the settings. If you remove Crust from the login items in System Settings, it stays removed.

## New versions

Four times a day Crust looks whether there is a new version. If so, a small arrow appears next to the tabs, and the Crust menu gets an entry, too. Both show what is new, straight from the [changelog](CHANGELOG.md), with a button that installs it and starts Crust again. Your tabs come back. If programs are still running in them, Crust asks first. Nothing is installed unless you press that button.

Crust only takes an update that is signed with the same certificate as itself, and the old version stays where it is until the new one has been checked. If you have built Crust yourself, or it may not write to its folder, the button leads to the download in the browser instead.

To find out about new versions it asks GitHub for the address of the latest release and, if that is a newer one, for the changelog. Nothing else is sent. "Look for new versions" in the settings switches it off.

## Keys

| Key | |
| --- | --- |
| Cmd+T, Cmd+W | open, close a tab |
| Cmd+Shift+T | bring back the tab closed last |
| Cmd+Shift+R | name the tab |
| Cmd+1 to Cmd+9 | go to a tab |
| Cmd+Shift+Left, Cmd+Shift+Right | previous, next tab |
| Cmd+Left, Cmd+Right | back, forward by a word |
| Home, End | start, end of the line |
| Shift+Return | new line, in programs that support it |
| Cmd+Backspace | delete the line |
| Cmd+click | open a link or file, or the menu of a pod |
| Cmd+F | search in the tab |
| Cmd+G, Cmd+Shift+G | next match further up, further down |
| Cmd+K | ask Claude Code or Codex |
| Cmd+H | talk to Home Assistant, once it is set up |
| Cmd+N | begin a new conversation, while one of these two lines is open |
| Cmd+Shift+K | clear the buffer |
| Cmd+Plus, Cmd+Minus, Cmd+0 | font size |
| Cmd+Comma | settings |
| Ctrl+Cmd+F | full screen |

Option types characters like `@` and `[` on a German keyboard. It is not a Meta key.

If a program is still running in a tab, Crust asks before it closes the tab. You can switch the question off in the settings. Quitting and closing the whole window still ask. Quitting also asks while Home Assistant has not answered yet, because it would stop halfway.

## Good to know

- Blur and the zoom in the fade use private macOS calls, since there are no public ones. Should Apple remove them, the window is just transparent and only fades.
- Every tab keeps 10,000 lines. Everything more than about a hundred lines above the screen is compressed after a second, so a full tab only adds about 2 MB. Scroll up and it comes back piece by piece. At the very top that is around 35 MB, until you return to the bottom. A search needs all of it at once.
- The picture of the window is the largest single piece of memory, so a bigger window needs more. It is given back while the window is hidden, which leaves about 16 MB.
- The black hole needs about 30 MB and the explosion about 50 MB while they play, and nothing afterwards.
- Opening the settings costs about 8 MB, which macOS keeps until you quit. The line for Home Assistant costs about 4 MB in the same way, from the first time you open it.
- The status bar stops measuring while the window is hidden.

## Build it yourself

You need the Xcode command line tools and a current Rust from [rustup](https://rustup.rs) (I use 1.101).

```sh
git clone https://github.com/orangecoding/crust.git
cd crust
./scripts/bundle.sh
cp -R dist/Crust.app /Applications/
```

The tests that need no window run with `cargo test`. Another one starts the real app and operates it. It takes the keyboard for about two minutes and needs an unlocked screen, so it only runs if you ask for it:

```sh
CRUST_UI_TEST=/tmp/crust-shots cargo test --test ui
```

## Releases

Raise the version in `Cargo.toml`, run `cargo check` so that `Cargo.lock` follows, write down in [CHANGELOG.md](CHANGELOG.md) what is new, and push to master. The rest happens on your own Mac, with the [GitHub CLI](https://cli.github.com):

```sh
./scripts/release.sh
```

It runs the tests, builds the last commit, signs it and asks before it publishes anything. With `--dry-run` it only builds the zip. GitHub used to do this after every push, but too often it had no Mac to spare.

The certificate for that is self-made, by [certificate.sh](scripts/certificate.sh). It costs nothing and Apple does not know it, but it tells macOS and Crust that two versions come from the same person. The secret half is in `~/.config/crust/signing.pem` and must not get lost: without it no installed Crust accepts another update. If you publish a fork, you need your own: delete `resources/signing.crt`, run `certificate.sh` and put the mark it prints into `install.sh`. Then replace `orangecoding/crust` with your repository in `install.sh`, `scripts/release.sh`, `src/install.rs`, `src/updates.rs` and this README. Otherwise your Crust looks for updates here, and refuses them because they have my signature.

Terminal emulation comes from [alacritty_terminal](https://crates.io/crates/alacritty_terminal).

## License

[Apache-2.0](LICENSE) with two additional conditions:

- Commons Clause: you may not sell the software, or sell a product or service whose value derives entirely or substantially from it. Using Crust at work is fine.
- Attribution and Naming Clause: derivative works must credit the original project "Crust" and its author, and they need written permission to go by a different name.

Because of these conditions Crust is source-available, not OSI open source. Read the full [LICENSE](LICENSE) before you build anything commercial on top of it.

The licenses of the libraries inside the app are collected while it is built. You find them in `Crust.app/Contents/Resources/ThirdPartyLicenses.txt`. If a library comes without its license text, the build stops and says which one.
