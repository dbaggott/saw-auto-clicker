# saw-auto-clicker

My kiddo complained to me that the auto-clickers he was finding were from "shady ass websites" that he didn't trust.  He asked me to make one for him and so it was that the SAW auto-clicker was born.  SAW stands for Shady Azz Website and the full experience is at https://shadyazzwebsite.dnbg.app 

It works according to his specifications -- it can be enabled or disabled with a configurable hot key. When enabled, holding the mouse button for longer than the configurable delay causes the mouse to start auto-clicking at the target clicks per second (also configurable). It can do the same for a key on the keyboard instead of the mouse. It includes optional jitter to provide some natural variation to the clicking (target speed and click spacing). After some use in the field, we added an allow list so that it only functions in allowed applications and doesn't accidentally wreak havoc somewhere else if you forget to disable it.

It probably works for trackpad-based clicking but that hasn't been tested on anything other than a Windows running in a VM on MacOS.

The auto-clicker runs on Windows-only currently.  Open an issue if you want it on another OS.

## Install

Download and run the installer from the [latest release](https://github.com/dbaggott/saw-auto-clicker/releases/latest).

It installs for your user only. The installer isn't signed so you may get warnings about that from Microsoft Defender, if that happens, you'll need to navigate through allowing the application.

## How to use it

When you start saw-auto-clicker, its settings window opens. Closing the window leaves it running in the system tray (the notification area, near the clock), as a saw-blade icon. Click that icon to enable or disable auto-clicking, open the settings again, or quit. Windows may tuck a new icon behind the ^ arrow next to the clock; you can drag it out onto the taskbar to keep it in view. Starting saw-auto-clicker again while it's running opens its settings window.

It only auto-clicks in the applications you allow, under **Applications** in the settings window, so a drag in File Explorer or a browser stays a drag. None are allowed at first: start the game or program you want, then add it there. The settings window also has a switch that enables and disables auto-clicking, as the tray menu and the hotkey do. An app is matched by its program's file name, so choosing one that hosts other programs, such as a Java runtime, turns on everything it runs.

Changes in the settings window are saved as you make them. The butterfly button sets the clicks per second to what a person can reach by butterfly clicking and turns on Jitter, which adds natural variation to the click rate.

To auto-press a key instead of clicking, set **Clicks** to **Key**, click the button showing the key, and press the key you want. It can be any key Windows sees, including Ctrl, Alt or Shift alone, and the left and right ones count as different keys. If you also select Ctrl, Alt, Shift or Win beside it, hold those down before the key; only the key itself is pressed repeatedly, and letting go of either stops it. A key goes to the window you are typing in, so it repeats in a game's chat box too.

Windows still acts on the repeated presses of keys it uses itself: Shift can bring up the Sticky Keys prompt (which you can turn off in Windows' accessibility settings), Win opens the Start menu, and Caps Lock turns on and off. The key can't be part of the toggle hotkey, so to repeat Ctrl, choose a hotkey without Ctrl in it. Let go of Ctrl, Alt, Shift or Win before pressing the toggle hotkey, since Windows ignores a hotkey pressed with an extra one of them down.

The settings should all be self-explanatory. If they are not, open an issue requesting clarification.

## Additional Notes

### What it sees of your keyboard

To notice that you are holding the chosen key, the app has to ask Windows to show it every key press. It does that only while **Clicks** is set to **Key**, compares each press with the key you chose and its Ctrl, Alt, Shift or Win, and keeps and sends nothing. With the mouse chosen, Windows only tells it about the toggle hotkey.

### Administrator windows

saw-auto-clicker can't click into a window running as administrator, such as Task Manager or a program you started with **Run as administrator**. Windows blocks a normal program from sending input to an elevated one. The app doesn't offer to run as administrator itself, because that seems unnecessary and shady to me. Open an issue if you want that for some reason.

## Development

`mise trust && mise install` installs the Rust toolchain pinned in `rust-toolchain.toml`, with its components and Windows targets; `mise.toml` points mise at that file rather than repeating the version. Without mise, `rustup toolchain install` does the same, and is what CI runs.

The workspace builds on any host. Windows-only code sits behind `cfg(windows)`, so on macOS or Linux `cargo clippy --workspace --all-targets` checks everything outside `cfg(windows)` and `cargo test -p saw-core` runs the core's tests.

To lint the Windows code from macOS or Linux, add `--target x86_64-pc-windows-msvc`. `crates/app/build.rs` then compiles the icon and version resource with `llvm-rc`, or with whatever `RC_PATH` names. Clippy never links, so without `llvm-rc` a stub that creates the file named by its `/fo<path>` argument is enough:

```sh
printf '#!/bin/sh\nfor a; do case $a in /fo*) touch "${a#/fo}";; esac; done\n' > /tmp/rc-stub && chmod +x /tmp/rc-stub
RC_PATH=/tmp/rc-stub cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc
```

Releases are cut by bumping `version` in the workspace `Cargo.toml` and adding a `## v<version>` section to `CHANGELOG.md`, which becomes the release notes, then running `cargo check` so `Cargo.lock` records the new version too; CI builds with `--locked` and fails on a stale lock file. When a push to main carries a version that has no release yet, CI tests and builds it as usual, installs and uninstalls the installer on x64 and Arm64, checks that the installed app reports the new version, and publishes a GitHub release tagged `v<version>` at that commit with the installer attached (`.github/workflows/release.yml`). A version with a hyphen, such as `1.0.0-rc.1`, publishes a pre-release. The download page links to the latest release, which GitHub never resolves to a pre-release.

The installer is an [Inno Setup](https://jrsoftware.org/isinfo.php) script, `installer/saw-auto-clicker.iss`, which CI compiles once from the x64 and arm64 builds; it installs the one native to the machine (`.github/workflows/build.yml`). `.github/scripts/check-installer.ps1` is the install and uninstall check CI runs on it.

The app's icon file, `crates/app/assets/saw-auto-clicker.ico`, is drawn by `crates/app/src/icon.rs`, and a test fails when the two differ. After changing the drawing, regenerate the file with `cargo test -p saw-app write_the_icon_file -- --ignored`.

### saw-measure

`saw-measure` is a developer tool for measuring click timing, not part of the app, and releases don't include it. Build it with `cargo build --release -p saw-measure`, or download it from a CI run's build artifacts. Quit saw-auto-clicker before running it: both mark their clicks the same way, so with both running, each clicks and `saw-measure` counts the app's clicks as its own.

### The download page

`site/` is the project's download page, [shadyazzwebsite.dnbg.app](https://shadyazzwebsite.dnbg.app): a deliberately shady-looking parody of a freeware download site, built with Eleventy. `cd site && npm install && npm run dev` serves it locally; `npm run build && npm test` checks the build against the host's content security policy and the page's promise that nothing entered on it leaves the browser. CI publishes each build of main; deploying it to the live site is a separate step.

## License

MIT; see [LICENSE](LICENSE).
