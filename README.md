
<p align="center">
  <a href="https://kitx.apps.crequency.com" target="_blank" rel="noopener noreferrer">
    <img width="100%" src="./assets/banner.svg" alt="KitX — an open, shared, connected tools platform">
  </a>
</p>

<p align="center">
  <a href="https://kitx.apps.crequency.com" target="_blank" rel="noopener noreferrer">
    <img width="128" src="https://github.com/Crequency/KitX/assets/50760269/d2f5ee3b-5e01-49d7-ae69-19318a74b8c2" alt="KitX Logo">
  </a>
</p>

<br>

<p align="center">
  Docs website: <a href="https://kitx.docs.crequency.com/en/">English</a> | <a href="https://kitx.docs.crequency.com/">简体中文</a>
  🌐
</p>

<br>

<p align="center">
  <a href="https://github.com/Crequency/KitX/actions/workflows/m0-ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Crequency/KitX/m0-ci.yml?branch=dev=main&label=M0%20CI" alt="M0 CI"></a>
  <a href="https://github.com/Crequency/KitX/actions/workflows/m1-standard.yml"><img src="https://img.shields.io/github/actions/workflow/status/Crequency/KitX/m1-standard.yml?branch=dev=main&label=M1%20Standard" alt="M1 Standard"></a>
  <a href="https://github.com/Crequency/KitX/actions/workflows/m2-kernel.yml"><img src="https://img.shields.io/github/actions/workflow/status/Crequency/KitX/m2-kernel.yml?branch=dev=main&label=M2%20Kernel" alt="M2 Kernel"></a>
  <a href="https://github.com/Crequency/KitX/actions/workflows/m3-network.yml"><img src="https://img.shields.io/github/actions/workflow/status/Crequency/KitX/m3-network.yml?branch=dev=main&label=M3%20Network" alt="M3 Network"></a>
  <a href="https://github.com/Crequency/KitX/actions/workflows/m4-intelligence.yml"><img src="https://img.shields.io/github/actions/workflow/status/Crequency/KitX/m4-intelligence.yml?branch=dev=main&label=M4%20Intelligence" alt="M4 Intelligence"></a>
</p>

<p align="center">
  <a href="./LICENSE"><img src="https://img.shields.io/github/license/Crequency/KitX" alt="License"></a>
  <a href="https://github.com/Crequency/KitX/releases"><img src="https://img.shields.io/github/downloads/Crequency/KitX/total?color=%239F7AEA" alt="Release Downloads"></a>
  <a href="#"><img src="https://img.shields.io/github/repo-size/Crequency/KitX?color=%234682B4" alt="GitHub Repo Size"></a>
  <a href="#"><img src="https://img.shields.io/github/languages/code-size/Crequency/KitX" alt="Code Size"></a>
  <a href="https://github.com/Crequency/KitX/commits/"><img src="https://img.shields.io/github/commit-activity/m/Crequency/KitX" alt="Commit Activity"></a>
</p>

<p align="center">
  <a href="https://github.com/Crequency/KitX/network/members"><img src="https://img.shields.io/github/forks/Crequency/KitX?style=social" alt="Forks"></a>
  <a href="https://github.com/Crequency/KitX?tab=stargazers"><img src="https://img.shields.io/github/stars/Crequency/KitX?style=social" alt="Stars"></a>
  <a href="https://github.com/Crequency/KitX?tab=watchers"><img src="https://img.shields.io/github/watchers/Crequency/KitX?style=social" alt="Watches"></a>
  <a href="https://github.com/Crequency/KitX/discussions"><img src="https://img.shields.io/github/discussions/Crequency/KitX?style=social" alt="Discussions"></a>
</p>

<!--

![ScreenShot of About View](https://raw.githubusercontent.com/Dynesshely/SmallStorge/master/Crequency-KitX/screenshot_about.png)

<br>

<details>
<summary>More Screenshots</summary>

<br>

![ScreenShot of About View](https://raw.githubusercontent.com/Dynesshely/SmallStorge/master/Crequency-KitX/screenshot_plugins.png)
![ScreenShot of About View](https://raw.githubusercontent.com/Dynesshely/SmallStorge/master/Crequency-KitX/screenshot_devices.png)
![ScreenShot of About View](https://raw.githubusercontent.com/Dynesshely/SmallStorge/master/Crequency-KitX/screenshot_update.png)

</details>

<br>

-->

# About

> `KitX Project` is going to build a world that everything is connected.

KitX is an open, shared, connected and free tools platform.

After plugins developed by developers with their prefered languages and frameworks uploading to plugins market, users can download and combine plugins they like.

Every plugin contains atomized and platform independent functions, which will be connected with other functions by KitX.

For example:

0. KitX is running on user's all devices
1. User pressed `Ctrl + Alt + A` which has been assigned to 'Cast remote screenshot' function from plugin 'Screenshot'
2. This function asked KitX for a remote device and suspended to wait KitX's response
3. User selected device 'DESKTOP-Bedroom' and KitX returned user's selection to function above
4. Function then asked KitX to call 'Cast screenshot' function from plugin 'Screenshot' on device 'DESKTOP-Bedroom'
5. Remote returned a screenshot and displayed on user's current device by local plugin

# Architecture

KitX uses a three-layer design

```plaintext
Plugin <-> Loader \
                   \
Plugin <-> Loader <-> Dashboard <-> User
                   /
Plugin <-> Loader /
```

The third party is responsible for referring to the documentation to implement the interface that the Plugin should implement.

How to implement the different frameworks of each language and the Loaders chosen to implement are different.

Each language or framework will have a corresponding Loader to achieve interoperability with Plugin, and Loader communicates with Dashboard through Socket, reporting the situation and passing commands.

Each of these three-layer designs can be replaced, and any layer can be customized or a third-party solution can be used.

In this way, plug-ins on other devices in the LAN can also be connected to the current device, so LAN interconnection can be achieved.

## Requirements

| platforms                                                                                 | versions                                          | x86           | arm                         | risc-v | mips | loongarch                                   |
|-------------------------------------------------------------------------------------------|---------------------------------------------------|---------------|-----------------------------|--------|------|---------------------------------------------|
| ![Windows](https://img.shields.io/badge/Windows-0078D6?logo=windows&logoColor=white)      | 10, 11                                            | `x32` , `x64` | `arm` , `arm64`             | :x:    | :x:  | :x:                                         |
| ![Linux](https://img.shields.io/badge/Linux-FCC624?logo=linux&logoColor=black)            | -                                                 | `x64`         | `arm` , `arm64`             | :x:    | :x:  | `loongarch32 (ToDo)` , `loongarch64 (ToDo)` |
| ![MacOS](https://img.shields.io/badge/mac%20os-000000?logo=macos&logoColor=F0F0F0)        | -                                                 | `x64`         | `arm64`                     | :x:    | :x:  | :x:                                         |
| ![Android](https://img.shields.io/badge/Android-3DDC84?logo=android&logoColor=white)      | Android 5.0 + (min: 21, compiled: 33, target: 33) | `x64`         | `armeabi-v7a` , `arm64-v8a` | :x:    | :x:  | :x:                                         |
| ![iOS](https://img.shields.io/badge/iOS-000000?logo=ios&logoColor=white)                  | iOS 12.0 +                                        | :x:           | `arm64`                     | :x:    | :x:  | :x:                                         |
| ![Raspberry Pi](https://img.shields.io/badge/-RaspberryPi-C51A4A?logo=Raspberry-Pi)       | -                                                 | :x:           | :x:                         | :x:    | :x:  | :x:                                         |
| ![Browser](https://img.shields.io/badge/Browser-4285F4?logo=GoogleChrome&logoColor=white) | -                                                 | :x:           | :x:                         | :x:    | :x:  | :x:                                         |

# Development

> We strongly suggest you to configure your ssh environment,
> in order to use git link format like “git@github.com:Crequency/KitX.git”
> instead of "https://github.com/Crequency/KitX.git"

1. Get source code

```shell
git clone git@github.com:Crequency/KitX.git
cd KitX
```

2. Init submodules

```shell
git submodule update --init --recursive
```

3. Setup

```shell
cheese setup --reference
```

# Versions Roadmap

The version currently under development:

| Version    | Info    | Code | Support    | Term               | Require                                                       | Runs on |
|------------|---------|------|------------|--------------------|---------------------------------------------------------------|---------|
| v3.25.04.x | Release | -    | developing | 2024.10 -> 2025.04 | `Desktop`: .Net 8 (Also Self-Contained) <br> `Mobile`: Native | Windows, Linux, macOS, Android, iOS, Raspberry Pi |

For the full version history — deprecated and unfinished versions — see **[docs/VERSIONS.md](./docs/VERSIONS.md)**.
Release notes are in [ChangeLog](./ChangeLog.md).

# Contributors

[![Contributors](https://contrib.rocks/image?repo=Crequency/KitX)](https://github.com/Crequency/KitX/graphs/contributors)

# Star History

[![Star History Chart](https://api.star-history.com/svg?repos=Crequency/KitX&type=Date&theme=dark)](https://star-history.com/#Crequency/KitX&Date)

# Thanks to

<p align="center">
  <a href="https://www.crequency.com" target="_blank" rel="noopener noreferer">
    <img width="115" src="https://img.migrating.dynesshely.top/icons/org/crequency/mhch.png" alt="Crequency Developer Community Logo"/>
  </a>
</p>

<h2 align="center"><b>Crequency</b><br>Developer Community</h2>

<p align="center">
    Thanks to the great ideas from <a href="https://www.crequency.com" target="_blank">Crequency Developer Community</a>, we can make the world better.
</p>

<br>
<br>

<p align="center">
  <a href="https://www.jetbrains.com/" target="_blank" rel="noopener noreferrer">
    <img width="128" src="https://resources.jetbrains.com/storage/products/company/brand/logos/jb_beam.svg" alt="JetBrains Logo">
  </a>
</p>

<h2 align="center"><b>JetBrains</b><br>Great Softwares for Developers</h2>

<p align="center">
    Thanks to the great tools from <a href="https://www.jetbrains.com/" target="_blank">JetBrains</a>, we can turn our ideas into reality.
</p>
