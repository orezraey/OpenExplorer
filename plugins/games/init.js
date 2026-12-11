const ui = require("@rune/ui");
const oe = require("@openexplorer");

const IMAGE_EXTS = new Set(["jpg", "jpeg", "png", "webp"]);
const PREFERRED = ["cover", "folder", "poster"];

const SIZES = {
    large: { label: "Large", w: 116, h: 174, tileW: 128 },
    medium: { label: "Medium", w: 84, h: 126, tileW: 96 },
};

const savedSize = oe.storage && typeof oe.storage.get === "function" ? oe.storage.get("coverSize") : null;
const cache = new Map();
let coverSize = savedSize === "medium" || savedSize === "large" ? savedSize : "large";
let selectedPath = null;

function extOf(name) {
    const dot = name.lastIndexOf(".");
    if (dot <= 0) return "";
    return name.slice(dot + 1).toLowerCase();
}

function stemOf(name) {
    const dot = name.lastIndexOf(".");
    return (dot <= 0 ? name : name.slice(0, dot)).toLowerCase();
}

function joinPath(base, name) {
    if (base.endsWith("/") || base.endsWith("\\")) return base + name;
    const sep = base.includes("\\") && !base.includes("/") ? "\\" : "/";
    return base + sep + name;
}

function isConfinementError(err) {
    const msg = String(err && err.message ? err.message : err);
    return msg.includes("outside allowed plugin roots");
}

function pickCover(entries) {
    const images = entries.filter((e) => !e.isDir && IMAGE_EXTS.has(extOf(e.name)));
    if (images.length === 0) return null;
    for (const pref of PREFERRED) {
        const hit = images.find((e) => stemOf(e.name) === pref);
        if (hit) return hit.name;
    }
    return images[0].name;
}

function ensureLoaded(folder, listingVersion) {
    const existing = cache.get(folder);
    if (existing && (existing.status === "loading" || existing.version === listingVersion)) {
        return existing;
    }
    const state = { status: "loading", version: listingVersion, games: [], error: null };
    cache.set(folder, state);
    task.spawn(async () => {
        try {
            const entries = await oe.list(folder);
            const dirs = entries.filter((e) => e.isDir);
            const games = await Promise.all(
                dirs.map(async (d) => {
                    const gameDir = joinPath(folder, d.name);
                    let cover = null;
                    try {
                        const files = await oe.list(gameDir);
                        const hit = pickCover(files);
                        if (hit) cover = joinPath(gameDir, hit);
                    } catch (err) {
                        if (isConfinementError(err)) throw err;
                        // Unreadable subfolder: still show the game tile without a cover.
                    }
                    return { name: d.name, path: gameDir, cover };
                }),
            );
            state.games = games;
            state.status = "ready";
        } catch (err) {
            if (isConfinementError(err)) {
                if (cache.get(folder) === state) cache.delete(folder);
                return;
            }
            state.error = String(err && err.message ? err.message : err);
            state.status = "error";
        }
    });
    return state;
}

function sizeButton(key, active, dark) {
    const spec = SIZES[key];
    return ui.row(
        {
            key: `size-${key}`,
            px: 10,
            py: 4,
            radius: 6,
            cursor: "pointer",
            fill: active ? "#2563eb" : "control-off",
            hover: active ? "#1d4ed8" : "hover",
            onPress() {
                coverSize = key;
                if (oe.storage && typeof oe.storage.set === "function") {
                    oe.storage.set("coverSize", key);
                }
            },
        },
        [
            ui.text(spec.label, {
                size: 12,
                weight: active ? "semibold" : "regular",
                color: active ? "#ffffff" : (dark ? "#e6e8ec" : "#1f2329"),
            }),
        ],
    );
}

function gameTile(game, spec, dark) {
    const isSelected = selectedPath === game.path;
    const selFill = dark ? "#24477a" : "#dbeafe";
    const selBorder = dark ? "#4c8bf5" : "#3b82f6";
    const cardBg = dark ? "#252830" : "#eef0f3";
    const placeholderInk = dark ? "#7d8594" : "#808287";

    const cover = game.cover
        ? ui.image({
              key: `img-${game.path}-${spec.w}`,
              path: game.cover,
              w: spec.w,
              h: spec.h,
              radius: 6,
          })
        : ui.col(
              {
                  w: spec.w,
                  h: spec.h,
                  radius: 6,
                  fill: cardBg,
                  center: true,
                  pad: 8,
              },
              [
                  ui.text("No cover", {
                      size: 11,
                      color: placeholderInk,
                      textAlign: "center",
                  }),
              ],
          );

    return ui.col(
        {
            key: `game-${game.name}`,
            w: spec.tileW,
            pad: 6,
            gap: 5,
            radius: 6,
            align: "center",
            cursor: "pointer",
            fill: isSelected ? selFill : undefined,
            hover: isSelected ? selFill : "hover",
            border: isSelected ? selBorder : undefined,
            borderWidth: isSelected ? 1 : 0,
            onPress() {
                if (selectedPath === game.path) {
                    selectedPath = null;
                    oe.navigate(game.path).catch(() => {});
                } else {
                    selectedPath = game.path;
                }
            },
        },
        [
            cover,
            ui.text(game.name, {
                size: 12,
                color: "text",
                textAlign: "center",
                maxLines: 2,
                truncate: true,
            }),
        ],
    );
}

module.exports = {
    name: "Games",
    version: "1.1",
    description: "Show game subfolders as a resizable cover grid (cover.png / cover.jpg)",
    commands: [
        {
            id: "games",
            label: "Show as games",
            view(view, folder, listingVersion) {
                const dark = Boolean(view.dark);
                const state = ensureLoaded(folder, listingVersion || 0);
                const spec = SIZES[coverSize];

                const header = ui.row(
                    {
                        w: "full",
                        px: 12,
                        py: 8,
                        gap: 8,
                        align: "center",
                    },
                    [
                        ui.text(
                            state.status === "ready"
                                ? `${state.games.length} ${state.games.length === 1 ? "game" : "games"}`
                                : "Loading games...",
                            { size: 12, color: "text-secondary", grow: 1 },
                        ),
                        sizeButton("medium", coverSize === "medium", dark),
                        sizeButton("large", coverSize === "large", dark),
                    ],
                );

                if (state.status === "error") {
                    return ui.col({ w: "full", h: "full", gap: 8 }, [
                        header,
                        ui.col({ pad: 16, grow: 1, center: true }, [
                            ui.text(state.error || "Could not read folder", { size: 13, color: "text-secondary" }),
                        ]),
                    ]);
                }

                if (state.status === "loading") {
                    return ui.col({ w: "full", h: "full" }, [
                        header,
                        ui.col({ pad: 16, grow: 1, center: true }, [
                            ui.text("Scanning folder...", { size: 13, color: "text-secondary" }),
                        ]),
                    ]);
                }

                if (state.games.length === 0) {
                    return ui.col({ w: "full", h: "full" }, [
                        header,
                        ui.col({ pad: 16, grow: 1, center: true }, [
                            ui.text("No game folders here", { size: 13, color: "text-secondary" }),
                        ]),
                    ]);
                }

                return ui.col({ w: "full", h: "full" }, [
                    header,
                    ui.row(
                        {
                            w: "full",
                            grow: 1,
                            minH: 0,
                            pad: 12,
                            gap: 8,
                            wrap: true,
                            scrollY: true,
                            align: "start",
                        },
                        state.games.map((g) => gameTile(g, spec, dark)),
                    ),
                ]);
            },
        },
    ],
};
