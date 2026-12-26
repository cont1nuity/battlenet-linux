//! Ready-made values offered next to the game settings fields.

pub(crate) struct Entry {
    pub text: &'static str,
    pub desc: &'static str,
}

/// Command line arguments worth knowing for a game; empty where none are known.
pub(crate) fn args(family: &str) -> &'static [Entry] {
    match family {
        "wow" => &[
            Entry { text: "-console", desc: "Enable the in-game console" },
            Entry { text: "-d3d11", desc: "Render with Direct3D 11" },
            Entry { text: "-d3d12", desc: "Render with Direct3D 12" },
        ],
        _ => &[],
    }
}

/// Environment variables that Proton, Wine and the graphics layers understand (Proton's own list is in its README).
pub(crate) const ENV: &[Entry] = &[
    // Proton: display and input
    Entry { text: "PROTON_ENABLE_WAYLAND=1", desc: "Run natively on Wayland instead of XWayland" },
    Entry { text: "PROTON_ENABLE_HDR=1", desc: "Turn on HDR (needs Wayland and an HDR display)" },
    Entry { text: "ENABLE_HDR_WSI=1", desc: "Turn on the Vulkan HDR layer, used with PROTON_ENABLE_HDR" },
    Entry { text: "PROTON_USE_XALIA=0", desc: "Turn off Xalia, the gamepad interface for menus" },
    Entry { text: "WINE_FULLSCREEN_INTEGER_SCALING=1", desc: "Sharp pixels when a lower resolution is scaled up" },
    Entry { text: "WINE_DISABLE_VULKAN_OPWR=1", desc: "Work around frame lag and flicker on Wayland" },
    Entry { text: "GAMEID=umu-default", desc: "Window class of the game, for window rules: umu-default gives steam_app_default" },
    Entry { text: "HOST_LC_ALL=en_US.UTF-8", desc: "Force a locale for the game, instead of LC_ALL" },
    // Proton: graphics layers
    Entry { text: "PROTON_USE_WINED3D=1", desc: "Use WineD3D (OpenGL) instead of DXVK" },
    Entry { text: "PROTON_NO_D3D11=1", desc: "Turn off Direct3D 11, for games that run better on D3D9" },
    Entry { text: "PROTON_NO_D3D10=1", desc: "Turn off Direct3D 10, for games that run better on D3D9" },
    Entry { text: "PROTON_DXVK_D3D8=1", desc: "Use DXVK for Direct3D 8 games" },
    Entry { text: "PROTON_ENABLE_NVAPI=1", desc: "Expose NVAPI to the game (DLSS on NVIDIA)" },
    Entry { text: "PROTON_DISABLE_NVAPI=1", desc: "Turn off NVAPI" },
    Entry { text: "PROTON_HIDE_NVIDIA_GPU=0", desc: "Let the game see an NVIDIA GPU as one" },
    Entry { text: "PROTON_HIDE_NVIDIA_GPU=1", desc: "Report NVIDIA GPUs as AMD, for games that need it" },
    // Proton: synchronization and memory
    Entry { text: "PROTON_NO_ESYNC=1", desc: "Turn off esync" },
    Entry { text: "PROTON_NO_FSYNC=1", desc: "Turn off fsync" },
    Entry { text: "PROTON_USE_NTSYNC=1", desc: "Use the kernel's NTSYNC (Proton-GE, needs the ntsync module)" },
    Entry { text: "PROTON_FORCE_LARGE_ADDRESS_AWARE=1", desc: "Let 32-bit programs use more than 2 GB of memory" },
    Entry { text: "PROTON_HEAP_DELAY_FREE=1", desc: "Delay freeing memory, to work around use-after-free bugs" },
    Entry { text: "PROTON_OLD_GL_STRING=1", desc: "Shorten the OpenGL extension list for old games that crash on it" },
    // Proton: logging
    Entry { text: "PROTON_LOG=1", desc: "Write a Proton log to your home folder" },
    Entry { text: "PROTON_LOG_DIR=/tmp", desc: "Folder for the Proton log (default: your home folder)" },
    Entry { text: "WINEDEBUG=-all", desc: "Silence Wine's debug output" },
    // DXVK and vkd3d-proton
    Entry { text: "DXVK_HUD=fps", desc: "Show a frame rate counter (DXVK)" },
    Entry { text: "DXVK_HUD=full", desc: "Show every DXVK statistic" },
    Entry { text: "DXVK_FRAME_RATE=60", desc: "Cap the frame rate (DXVK)" },
    Entry { text: "DXVK_ASYNC=1", desc: "Compile shaders in the background (Proton-GE and async DXVK builds)" },
    Entry { text: "DXVK_LOG_LEVEL=none", desc: "Turn off DXVK's log" },
    Entry { text: "DXVK_ENABLE_NVAPI=1", desc: "Do not hide NVAPI from DXVK (DLSS)" },
    Entry { text: "VKD3D_CONFIG=dxr", desc: "Turn on ray tracing for Direct3D 12 (vkd3d-proton)" },
    Entry { text: "VKD3D_FEATURE_LEVEL=12_2", desc: "Report this Direct3D 12 feature level (vkd3d-proton)" },
    // Wine and shader caches
    Entry { text: "WINE_SIMULATE_WRITECOPY=1", desc: "Copy-on-write for loaded files, needed by some anti-cheat and launchers (Wine staging, Proton-GE)" },
    Entry { text: "STAGING_SHARED_MEMORY=1", desc: "Faster shared memory in Wine staging builds" },
    Entry { text: "__GL_SHADER_DISK_CACHE=1", desc: "Keep NVIDIA's compiled shaders on disk" },
    Entry { text: "__GL_SHADER_DISK_CACHE_SIZE=21474836480", desc: "Size limit of NVIDIA's shader cache, in bytes (20 GB; 10 GB for the one in the Wine prefix)" },
    Entry { text: "__GL_SHADER_DISK_CACHE_PATH=/tmp", desc: "Folder for NVIDIA's shader cache (default: the game's Wine prefix)" },
    Entry { text: "DXVK_STATE_CACHE_PATH=/tmp", desc: "Folder for DXVK's shader state cache" },
    // Overlays and capture
    Entry { text: "OBS_VKCAPTURE=1", desc: "Let OBS capture the game through obs-vkcapture, if it is installed" },
    Entry { text: "ENABLE_VKBASALT=1", desc: "Apply vkBasalt post-processing, if it is installed" },
    // Overlays and drivers
    Entry { text: "MANGOHUD=1", desc: "Show the MangoHud overlay, if it is installed" },
    Entry { text: "DRI_PRIME=1", desc: "Run on the discrete GPU of a hybrid laptop (Mesa)" },
    Entry { text: "mesa_glthread=true", desc: "Threaded OpenGL in Mesa" },
    Entry { text: "__NV_PRIME_RENDER_OFFLOAD=1", desc: "Run on the NVIDIA GPU of a hybrid laptop" },
    Entry { text: "__GLX_VENDOR_LIBRARY_NAME=nvidia", desc: "Use NVIDIA's OpenGL on a hybrid laptop" },
    Entry { text: "__GL_THREADED_OPTIMIZATIONS=1", desc: "Threaded OpenGL on NVIDIA" },
    Entry { text: "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1", desc: "Keep NVIDIA's shader cache from being trimmed" },
    Entry { text: "SDL_VIDEODRIVER=x11", desc: "Make SDL games use X11 instead of Wayland" },
    Entry { text: "MOZ_ENABLE_WAYLAND=1", desc: "Make Firefox and other Gecko-based programs use Wayland" },
    Entry { text: "PULSE_LATENCY_MSEC=60", desc: "Raise the audio buffer to stop crackling with PulseAudio and PipeWire" },
];
