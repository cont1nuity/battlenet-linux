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

/// Environment variables that Proton and its graphics layers understand.
pub(crate) const ENV: &[Entry] = &[
    Entry { text: "PROTON_ENABLE_WAYLAND=1", desc: "Run natively on Wayland instead of XWayland" },
    Entry { text: "PROTON_ENABLE_NVAPI=1", desc: "Expose NVAPI to the game (DLSS on NVIDIA)" },
    Entry { text: "PROTON_USE_WINED3D=1", desc: "Use WineD3D (OpenGL) instead of DXVK" },
    Entry { text: "PROTON_NO_ESYNC=1", desc: "Turn off esync" },
    Entry { text: "PROTON_NO_FSYNC=1", desc: "Turn off fsync" },
    Entry { text: "PROTON_LOG=1", desc: "Write a Proton log to your home folder" },
    Entry { text: "PROTON_HIDE_NVIDIA_GPU=0", desc: "Let the game see an NVIDIA GPU as one" },
    Entry { text: "DXVK_HUD=fps", desc: "Show a frame rate counter (DXVK)" },
    Entry { text: "DXVK_FRAME_RATE=60", desc: "Cap the frame rate (DXVK)" },
    Entry { text: "MANGOHUD=1", desc: "Show the MangoHud overlay, if it is installed" },
    Entry { text: "WINEDEBUG=-all", desc: "Silence Wine's debug output" },
    Entry { text: "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1", desc: "Keep NVIDIA's shader cache from being trimmed" },
];
