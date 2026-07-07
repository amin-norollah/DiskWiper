# dist/; ready-to-run program

This folder holds the compiled `diskwiper.exe` that end users can download and
run **without installing Rust**.

## Download and use (no building)

For most people this is all you need. You do **not** have to install Rust.

1. Download **`diskwiper.exe`** from the [`dist/`](dist/) folder (or from the
   project's Releases page).
2. Put it somewhere easy, like your Desktop.
3. Open **PowerShell as Administrator**
4. Go to where you saved it and run it:

```powershell
cd $HOME\Desktop

.\diskwiper.exe list             # show your drives
.\diskwiper.exe analyze D:       # look at drive D:, changes nothing
.\diskwiper.exe wipe D:          # clean free space on D: (it asks first)
```

The program shows a plan and asks you to confirm before it writes anything.

> The first time you run it, Windows may show a blue "Windows protected your PC"
> box because the file is not signed. Click **More info → Run anyway**.

## How to produce and place the exe (maintainers)

After installing the toolchain (see the main README), from the project root:

```powershell
cargo build --release
copy target\release\diskwiper.exe dist\diskwiper.exe
```

The build is configured (see `.cargo/config.toml`) to statically link the C
runtime, so the resulting `diskwiper.exe` is self-contained and runs on any
Windows 10/11 machine with nothing else to install.

> Note: the `.exe` is not code-signed, so Windows SmartScreen may show a warning
> the first time it runs ("More info" → "Run anyway").
