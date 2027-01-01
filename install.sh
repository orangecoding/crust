#!/bin/sh
# Installs Crust, or brings it up to date:
#
#   curl -fsSL https://raw.githubusercontent.com/orangecoding/crust/master/install.sh | sh
#
# It takes the latest release from GitHub, checks who has signed it and puts it into the Applications
# folder. It changes nothing else and needs no password.
set -eu

stop() { printf '%s\n' "$*" >&2; exit 1; }

install() {
    releases=https://github.com/orangecoding/crust/releases
    # The certificate of Crust, see scripts/certificate.sh.
    signed='identifier "com.github.orangecoding.crust" and certificate leaf = H"05E5171F0492BFA68936C250DBBB2F1CC814FF4D"'

    [ "$(uname -s)" = Darwin ] || stop "Crust only runs on macOS."
    # A shell under Rosetta believes that it is on an Intel Mac.
    [ "$(sysctl -n hw.optional.arm64 2> /dev/null)" = 1 ] || stop "Crust needs a Mac with Apple silicon."
    [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ] || stop "Crust needs macOS 14 or later."

    page=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$releases/latest") || stop "GitHub does not answer."
    version=${page##*/v}
    echo "$version" | grep -qx '[0-9][0-9.]*' || stop "There is no release at $page."

    # Where it is already, otherwise where apps belong. Not everybody may write there.
    folder=/Applications
    if [ ! -d "$folder/Crust.app" ] && [ -d "$HOME/Applications/Crust.app" ] || [ ! -w "$folder" ]; then
        folder=$HOME/Applications
        mkdir -p "$folder"
    fi
    app=$folder/Crust.app

    # Next to the old one. There, putting the new one in its place is only a change of names.
    work=$(mktemp -d "$folder/.Crust.XXXXXX") || stop "Could not write to $folder."
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    echo "Loading Crust $version"
    curl -fsSL -o "$work/crust.zip" "$releases/download/v$version/Crust-$version-arm64.zip" || stop "The download did not work."
    ditto -x -k "$work/crust.zip" "$work/new"
    new=$work/new/Crust.app
    # codesign follows a link, but mv moves the link itself. Without one, and with nothing beside the
    # app, what gets installed is what was checked. The app that is released has no links.
    strange=$(find "$work/new" ! -type d ! -type f 2>&1) || strange=yes
    if [ -n "$strange" ] || [ ! -d "$new" ] || [ "$(ls -A "$work/new")" != Crust.app ]; then
        stop "This is not the Crust that was released, so it was not installed."
    fi
    codesign --verify --strict -R="$signed" "$new" || stop "This is not signed by Crust, so it was not installed."
    # An old one has the right signature as well.
    there=$(plutil -extract CFBundleShortVersionString raw "$new/Contents/Info.plist") || there=unknown
    [ "$there" = "$version" ] || stop "This is not Crust $version but $there, so it was not installed."

    # The old one stays until the new one is in its place. Nobody can interrupt that halfway.
    trap '' HUP INT TERM
    if [ -e "$app" ]; then
        mv "$app" "$work/old" || stop "macOS does not let this terminal replace $app. Move it to the trash and try again."
    fi
    if ! mv "$new" "$app"; then
        if [ -e "$work/old" ] && ! mv "$work/old" "$app"; then
            trap - EXIT
            stop "Could not write to $folder. Your old Crust is in $work/old."
        fi
        stop "Could not write to $folder."
    fi
    trap - HUP INT TERM

    echo "Crust $version is in $folder."
    # With -a, because without it pgrep does not tell if this runs in a tab of Crust.
    program=$(printf '%s' "$app/Contents/MacOS/crust" | sed 's/[][\.*^$+?(){}|]/\\&/g')
    if pgrep -aqf "^$program( |\$)"; then
        echo "It is still running in the old version. Quit it and open it again."
    else
        open "$app"
    fi
}

# On the last line, so that half a download does nothing.
install
