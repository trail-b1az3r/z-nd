# apps — desktop apps

::: module apps — list, find, launch and open desktop apps; notifications; XDG folders

`apps` is a built-in plugin (a [script extender](extending.md#script-extenders)) for programs that work with the desktop's applications. It reads the freedesktop `.desktop` entries that app launchers use, so it sees the same apps your menu does, Flatpaks included. Like [os](library-os.md) it leaves the sandbox, so a project lists it:

```toml
[extenders]
use = ["apps"]
```

```text
import apps

fn Main() {
    for a in apps.find("browser") {
        Printl(a.name, "  ", a.id)
    }
    apps.launch("firefox", "https://example.com")
    apps.open("notes.txt")                  // with its default app
    apps.notify("Done", "the build finished")
    Printl(apps.config_dir("myapp"))        // ~/.config/myapp
}
```

An app is a map with `id` (the `.desktop` file's name without `.desktop`, such as `org.mozilla.firefox`), `name`, `generic`, `comment`, `exec`, `icon`, `terminal`, `categories`, `keywords` and `path`.

## Finding apps

::: function apps.list(hidden=false)
Every installed app, sorted by name. Entries marked `NoDisplay` or `Hidden` are left out unless `hidden` is true. The first file found for an id wins, in the order the desktop uses: `$XDG_DATA_HOME/applications`, then each of `$XDG_DATA_DIRS`, then Flatpak's exports.
:::
::: function apps.find(text)
Apps that match `text`, best first: an exact id or name, then names that start with it, then names, generic names, comments, keywords and categories that contain it. Case doesn't matter.
:::
::: function apps.get(id_or_name)
The app with that id (`.desktop` optional), or the best match for a name; `null` if there's none.
:::
::: function apps.command(id_or_name, files...)
The command `apps.launch` would run, as a list: the entry's `Exec` with its field codes (`%f %F %u %U %i %c %k`) filled in from `files`.
:::
::: function apps.dirs()
The folders searched for `.desktop` files.
:::

## Running apps

::: function apps.launch(id_or_name, files...)
Starts the app in the background, detached from the program, with any files or links as its arguments; gives its process id. An app that runs in a terminal is started in `$TERMINAL`, or the first of kitty, foot, alacritty, wezterm, konsole, gnome-terminal and xterm that's installed. An unknown app is an error.
:::
::: function apps.open(file_or_link)
Opens a file, folder or link with its default app (`xdg-open`, or `gio open`); gives the opener's process id.
:::
::: function apps.running(name)
The process ids of running programs with that name (as `/proc/<pid>/comm` shows it), in order; an empty list if none.
:::
::: function apps.notify(title, body=None)
Shows a desktop notification with `notify-send`; `true` if it was shown. Without libnotify installed it's an error.
:::

## App folders

Each takes an optional app name and adds it to the folder; each follows its XDG variable when that's set.

::: function apps.config_dir(name=None)
`$XDG_CONFIG_HOME`, or `~/.config`.
:::
::: function apps.data_dir(name=None)
`$XDG_DATA_HOME`, or `~/.local/share`.
:::
::: function apps.cache_dir(name=None)
`$XDG_CACHE_HOME`, or `~/.cache`.
:::
::: function apps.state_dir(name=None)
`$XDG_STATE_HOME`, or `~/.local/state`.
:::

The folders aren't created; use [os](library-os.md) for that.
