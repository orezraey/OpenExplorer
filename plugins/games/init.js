const ui = require("@rune/ui");
const oe = require("@openexplorer");

const IMAGE_EXTS = new Set(["jpg", "jpeg", "png", "webp"]);
const PREFERRED = ["cover", "folder", "poster"];
const MAX_COVER_MAP_ENTRIES = 400;
const MAX_CONCURRENT_LOOKUPS = 3;

const MIN_COVER_W = 64;
const MAX_COVER_W = 280;
const DEFAULT_COVER_W = 144;
const ZOOM_STEP = 16;

const PRESETS = [
    { key: "small", label: "S", w: 80 },
    { key: "medium", label: "M", w: 128 },
    { key: "large", label: "L", w: 176 },
    { key: "xl", label: "XL", w: 240 },
];

const LEGACY_SIZES = { small: 80, medium: 128, large: 176 };

function clampCoverW(n) {
    if (typeof n !== "number" || !Number.isFinite(n)) return DEFAULT_COVER_W;
    return Math.max(MIN_COVER_W, Math.min(MAX_COVER_W, Math.round(n)));
}

function coverSpec(w) {
    const clamped = clampCoverW(w);
    return {
        w: clamped,
        h: Math.round(clamped * 1.5),
        tileW: clamped + 12,
        radius: clamped >= 176 ? 8 : 6,
        fontSize: clamped >= 176 ? 13 : clamped <= 88 ? 11 : 12,
    };
}

function loadInitialCoverWidth() {
    if (!oe.storage || typeof oe.storage.get !== "function") return DEFAULT_COVER_W;
    const savedW = oe.storage.get("coverWidth");
    if (typeof savedW === "number" && Number.isFinite(savedW)) {
        return clampCoverW(savedW);
    }
    const legacy = oe.storage.get("coverSize");
    if (typeof legacy === "string" && Object.hasOwn(LEGACY_SIZES, legacy)) {
        return LEGACY_SIZES[legacy];
    }
    return DEFAULT_COVER_W;
}

const cache = new Map();
let coverWidth = loadInitialCoverWidth();
let zoomRemainder = 0;
let selectedPath = null;
let mapSeq = 0;

function setCoverWidth(next) {
    const clamped = clampCoverW(next);
    if (clamped === MIN_COVER_W || clamped === MAX_COVER_W) {
        zoomRemainder = 0;
    }
    if (clamped === coverWidth) return;
    coverWidth = clamped;
    if (oe.storage && typeof oe.storage.set === "function") {
        try {
            oe.storage.set("coverWidth", clamped);
        } catch (_) {}
    }
}

function applyZoomDelta(delta) {
    if (typeof delta !== "number" || !Number.isFinite(delta) || delta === 0) return;
    zoomRemainder += delta * ZOOM_STEP;
    const px = Math.trunc(zoomRemainder);
    if (px === 0) return;
    zoomRemainder -= px;
    setCoverWidth(coverWidth + px);
}

function readCoverMap() {
    const out = Object.create(null);
    if (!oe.storage || typeof oe.storage.get !== "function") return out;
    const raw = oe.storage.get("coverMap");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
    for (const k of Object.keys(raw)) {
        const v = raw[k];
        if (v && typeof v === "object") {
            out[k] = v;
            if (typeof v.t === "number" && v.t > mapSeq) mapSeq = v.t;
        }
    }
    return out;
}

function writeCoverMap(map) {
    if (!oe.storage || typeof oe.storage.set !== "function") return;
    const entries = Object.keys(map).map((k) => [k, Number(map[k] && map[k].t) || 0]);
    if (entries.length > MAX_COVER_MAP_ENTRIES || JSON.stringify(map).length > 56000) {
        entries.sort((a, b) => a[1] - b[1]);
        let i = 0;
        while (
            i < entries.length &&
            (Object.keys(map).length > MAX_COVER_MAP_ENTRIES || JSON.stringify(map).length > 56000)
        ) {
            delete map[entries[i][0]];
            i++;
        }
    }
    if (Object.keys(map).length === 0) {
        try {
            oe.storage.remove("coverMap");
        } catch (_) {}
        return;
    }
    while (Object.keys(map).length > 0) {
        try {
            oe.storage.set("coverMap", map);
            return;
        } catch (_) {
            const oldest = Object.keys(map).sort(
                (a, b) => (Number(map[a] && map[a].t) || 0) - (Number(map[b] && map[b].t) || 0),
            )[0];
            if (!oldest) break;
            delete map[oldest];
        }
    }
    try {
        oe.storage.remove("coverMap");
    } catch (_) {}
}

function mergeCoverMap(deletes, upserts) {
    const map = readCoverMap();
    let changed = false;
    if (deletes) {
        for (const k of deletes) {
            if (Object.hasOwn(map, k)) {
                delete map[k];
                changed = true;
            }
        }
    }
    if (upserts) {
        for (const k of Object.keys(upserts)) {
            map[k] = upserts[k];
            changed = true;
        }
    }
    if (changed) {
        writeCoverMap(map);
    }
}

function getSgdbKey() {
    if (!oe.settings || typeof oe.settings.get !== "function") return "";
    const v = oe.settings.get("sgdbApiKey");
    return typeof v === "string" ? v.trim() : "";
}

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

function isPermissionError(err) {
    const msg = String(err && err.message ? err.message : err);
    return msg.includes("permission required");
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

function cleanGameTitle(folderName) {
    let s = String(folderName || "");
    s = s.replace(/\[[^\]]*\]|\([^)]*\)|\{[^}]*\}/g, " ");
    s = s.replace(
        /\b(?:v?\d+(?:\.\d+){1,3}|build\s*\d+|r\d{3,}|multi\d+|fitgirl|dodi|elamigos|codex|skidrow|plaza|cpy|empress|goldberg|gog|tenoke|rune|flt|kaos|repack)\b/gi,
        " ",
    );
    s = s.replace(/[._]+/g, " ");
    s = s.replace(/[\s\-–—]+$/g, "").replace(/\s+/g, " ").trim();
    return s || String(folderName || "").trim();
}

function normMatch(s) {
    return String(s || "")
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, " ")
        .trim();
}

async function headOk(url) {
    const r = await oe.fetch(url, { method: "HEAD" });
    return {
        ok: Boolean(r && r.ok),
        conclusive: Boolean(r && ((r.status >= 200 && r.status < 300) || r.status === 404)),
    };
}

async function lookupSteamBrowseAsset(appid) {
    const inputJson = JSON.stringify({
        ids: [{ appid: Number(appid) }],
        context: { language: "english", country_code: "US" },
        data_request: { include_assets: true },
    });
    const browseUrl =
        "https://api.steampowered.com/IStoreBrowseService/GetItems/v1/?input_json=" +
        encodeURIComponent(inputJson);
    const resp = await oe.fetch(browseUrl);
    if (!resp) return { url: null, conclusive: false };
    if (!resp.ok) {
        return { url: null, conclusive: resp.status === 404 };
    }
    if (!resp.text) return { url: null, conclusive: false };
    let data = null;
    try {
        data = JSON.parse(resp.text);
    } catch (_) {
        return { url: null, conclusive: false };
    }
    const items =
        data && data.response && Array.isArray(data.response.store_items)
            ? data.response.store_items
            : [];
    const assets = items[0] && items[0].assets ? items[0].assets : null;
    const fmt = assets && typeof assets.asset_url_format === "string" ? assets.asset_url_format : "";
    if (!assets || !fmt.includes("${FILENAME}")) {
        return { url: null, conclusive: false };
    }

    let anyConclusive = false;
    for (const field of ["library_capsule", "library_capsule_2x", "header"]) {
        const fn = assets[field];
        if (typeof fn !== "string" || !fn) continue;
        const rel = fmt.replace("${FILENAME}", fn);
        if (!rel || rel.startsWith("/") || rel.includes("..") || rel.includes("://") || /\s/.test(rel)) {
            continue;
        }
        const url = "https://shared.fastly.steamstatic.com/store_item_assets/" + rel;
        const res = await headOk(url);
        if (res.ok) return { url, conclusive: true };
        if (res.conclusive) anyConclusive = true;
    }
    return { url: null, conclusive: anyConclusive };
}

async function lookupSteamCover(title) {
    const searchUrl =
        "https://store.steampowered.com/api/storesearch/?term=" +
        encodeURIComponent(title) +
        "&l=english&cc=US";
    const resp = await oe.fetch(searchUrl);
    if (!resp) return { url: null, conclusive: false };
    if (!resp.ok) {
        return { url: null, conclusive: resp.status === 404 };
    }
    if (!resp.text) return { url: null, conclusive: false };
    let data = null;
    try {
        data = JSON.parse(resp.text);
    } catch (_) {
        return { url: null, conclusive: false };
    }
    const items = data && Array.isArray(data.items) ? data.items : [];
    if (items.length === 0) return { url: null, conclusive: true };
    const wanted = normMatch(title);
    const exact = items.find((it) => normMatch(it && it.name) === wanted);
    const picked = exact || items[0];
    const appid = picked && picked.id != null ? String(picked.id) : "";
    if (!/^\d+$/.test(appid)) return { url: null, conclusive: true };

    let browseErr = null;
    let browseConclusive = false;
    try {
        const bRes = await lookupSteamBrowseAsset(appid);
        if (bRes.url) return { url: bRes.url, conclusive: true };
        browseConclusive = bRes.conclusive;
    } catch (err) {
        if (isPermissionError(err)) {
            browseErr = err;
        }
    }

    const portrait = `https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${appid}/library_600x900.jpg`;
    const pRes = await headOk(portrait);
    if (pRes.ok) return { url: portrait, conclusive: true };

    const header = `https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${appid}/header.jpg`;
    const hRes = await headOk(header);
    if (hRes.ok) return { url: header, conclusive: true };

    if (browseErr) {
        throw browseErr;
    }
    return { url: null, conclusive: browseConclusive || pRes.conclusive || hRes.conclusive };
}

async function lookupSgdbCover(title, apiKey) {
    const headers = { Authorization: `Bearer ${apiKey}` };
    const searchUrl = "https://www.steamgriddb.com/api/v2/search/autocomplete/" + encodeURIComponent(title);
    const resp = await oe.fetch(searchUrl, { headers });
    if (!resp) return { url: null, conclusive: false };
    if (!resp.ok) {
        return { url: null, conclusive: resp.status === 404 || resp.status === 401 || resp.status === 403 };
    }
    if (!resp.text) return { url: null, conclusive: false };
    let data = null;
    try {
        data = JSON.parse(resp.text);
    } catch (_) {
        return { url: null, conclusive: false };
    }
    const items = data && Array.isArray(data.data) ? data.data : [];
    if (items.length === 0) return { url: null, conclusive: true };
    const wanted = normMatch(title);
    const exact = items.find((it) => normMatch(it && it.name) === wanted);
    const picked = exact || items[0];
    const gid = picked && picked.id != null ? String(picked.id) : "";
    if (!/^\d+$/.test(gid)) return { url: null, conclusive: true };

    const candidates = [
        `https://www.steamgriddb.com/api/v2/grids/game/${gid}?dimensions=600x900&types=static`,
        `https://www.steamgriddb.com/api/v2/grids/game/${gid}?types=static`,
    ];
    let anyConclusive = false;
    for (const gridUrl of candidates) {
        const gResp = await oe.fetch(gridUrl, { headers });
        if (!gResp) continue;
        if (gResp.status === 404 || (gResp.status >= 200 && gResp.status < 300)) {
            anyConclusive = true;
        }
        if (!gResp.ok || !gResp.text) continue;
        try {
            const gData = JSON.parse(gResp.text);
            const grids = gData && Array.isArray(gData.data) ? gData.data : [];
            const hit = grids.find(
                (g) => g && typeof g.url === "string" && g.url.startsWith("https://cdn2.steamgriddb.com/"),
            );
            if (hit) return { url: hit.url, conclusive: true };
        } catch (_) {
            // Try fallback query.
        }
    }
    return { url: null, conclusive: anyConclusive };
}

async function resolveOnlineCovers(folder, state) {
    if (state.resolving) return;
    state.resolving = true;
    state.needsNetworkPerm = false;
    const sgdbKey = getSgdbKey();
    state.lastSgdbKey = sgdbKey;
    const snapshotMap = readCoverMap();
    const queue = [];

    for (const game of state.games) {
        if (game.localCover || game.remoteUrl) continue;
        const cached = Object.hasOwn(snapshotMap, game.lookupKey) ? snapshotMap[game.lookupKey] : null;
        if (cached && typeof cached.u === "string" && cached.u.startsWith("https://")) {
            game.remoteUrl = cached.u;
            continue;
        }
        if (cached && cached.none && (cached.triedSgdb || !sgdbKey)) {
            continue;
        }
        game.fetching = true;
        queue.push(game);
    }

    if (queue.length === 0) {
        state.resolving = false;
        return;
    }

    let delta = Object.create(null);
    let deltaCount = 0;
    let cursor = 0;

    function flushDelta() {
        if (deltaCount === 0) return;
        const batch = delta;
        delta = Object.create(null);
        deltaCount = 0;
        mergeCoverMap(null, batch);
    }

    async function worker() {
        while (cursor < queue.length) {
            if (cache.get(folder) !== state || state.needsNetworkPerm) {
                return;
            }
            const game = queue[cursor++];
            let foundUrl = null;
            let steamConclusive = false;
            let sgdbConclusive = !sgdbKey;
            let triedSgdb = Boolean(sgdbKey);
            try {
                const sRes = await lookupSteamCover(game.title);
                foundUrl = sRes.url;
                steamConclusive = sRes.conclusive;
            } catch (err) {
                if (isPermissionError(err)) {
                    state.needsNetworkPerm = true;
                    game.fetching = false;
                    return;
                }
            }
            if (cache.get(folder) !== state) {
                game.fetching = false;
                return;
            }
            if (!foundUrl && sgdbKey && !state.needsNetworkPerm) {
                try {
                    const gRes = await lookupSgdbCover(game.title, sgdbKey);
                    foundUrl = gRes.url;
                    sgdbConclusive = gRes.conclusive;
                } catch (err) {
                    if (isPermissionError(err)) {
                        triedSgdb = false;
                        sgdbConclusive = false;
                    } else {
                        sgdbConclusive = false;
                    }
                }
            } else if (!sgdbKey) {
                triedSgdb = false;
            }

            game.fetching = false;
            if (cache.get(folder) !== state) return;

            if (foundUrl) {
                game.remoteUrl = foundUrl;
                delta[game.lookupKey] = { u: foundUrl, t: ++mapSeq };
                deltaCount++;
            } else if (!state.needsNetworkPerm && steamConclusive && sgdbConclusive) {
                delta[game.lookupKey] = { none: 1, triedSgdb, t: ++mapSeq };
                deltaCount++;
            }
            if (deltaCount >= 5) {
                flushDelta();
            }
        }
    }

    const workers = [];
    const n = Math.min(MAX_CONCURRENT_LOOKUPS, queue.length);
    for (let i = 0; i < n; i++) {
        workers.push(worker());
    }
    try {
        await Promise.all(workers);
    } finally {
        for (const g of queue) {
            g.fetching = false;
        }
        state.resolving = false;
        if (cache.get(folder) === state) {
            flushDelta();
        }
    }
}

function loadFolder(folder, listingVersion, forceRefresh) {
    const state = {
        status: "loading",
        version: listingVersion,
        games: [],
        error: null,
        needsNetworkPerm: false,
        resolving: false,
        lastSgdbKey: getSgdbKey(),
    };
    cache.set(folder, state);

    task.spawn(async () => {
        try {
            const entries = await oe.list(folder);
            if (cache.get(folder) !== state) return;
            const dirs = entries.filter((e) => e.isDir);
            const deletes = forceRefresh ? [] : null;
            const games = await Promise.all(
                dirs.map(async (d) => {
                    const gameDir = joinPath(folder, d.name);
                    const title = cleanGameTitle(d.name);
                    const lookupKey = normMatch(title) || d.name.toLowerCase();
                    if (deletes) deletes.push(lookupKey);
                    let localCover = null;
                    try {
                        const files = await oe.list(gameDir);
                        const hit = pickCover(files);
                        if (hit) localCover = joinPath(gameDir, hit);
                    } catch (err) {
                        if (isConfinementError(err)) throw err;
                    }
                    return {
                        name: d.name,
                        title,
                        lookupKey,
                        path: gameDir,
                        localCover,
                        remoteUrl: null,
                        fetching: false,
                    };
                }),
            );
            if (cache.get(folder) !== state) return;
            if (deletes && deletes.length > 0) {
                mergeCoverMap(deletes, null);
            }
            state.games = games;
            state.status = "ready";
            await resolveOnlineCovers(folder, state);
        } catch (err) {
            if (isConfinementError(err)) {
                if (cache.get(folder) === state) cache.delete(folder);
                return;
            }
            if (cache.get(folder) === state) {
                state.error = String(err && err.message ? err.message : err);
                state.status = "error";
            }
        }
    });
    return state;
}

function ensureLoaded(folder, listingVersion) {
    const existing = cache.get(folder);
    if (existing && (existing.status === "loading" || existing.version === listingVersion)) {
        const curSgdbKey = getSgdbKey();
        if (
            existing.status === "ready" &&
            !existing.resolving &&
            ((curSgdbKey && curSgdbKey !== existing.lastSgdbKey) ||
                (existing.needsNetworkPerm && existing.retryPermVersion !== listingVersion))
        ) {
            if (existing.needsNetworkPerm) {
                existing.retryPermVersion = listingVersion;
            }
            task.spawn(async () => {
                await resolveOnlineCovers(folder, existing);
            });
        }
        return existing;
    }
    return loadFolder(folder, listingVersion, false);
}

function stepSizeButton(key, label, disabled, delta, dark) {
    return ui.row(
        {
            key,
            px: 8,
            py: 4,
            radius: 6,
            cursor: disabled ? "default" : "pointer",
            fill: "control-off",
            hover: disabled ? "control-off" : "hover",
            onPress() {
                if (!disabled) {
                    zoomRemainder = 0;
                    setCoverWidth(coverWidth + delta);
                }
            },
        },
        [
            ui.text(label, {
                size: 12,
                weight: "semibold",
                color: disabled ? "text-muted" : (dark ? "#e6e8ec" : "#1f2329"),
            }),
        ],
    );
}

function presetButton(preset, active, dark) {
    return ui.row(
        {
            key: `size-${preset.key}`,
            px: 8,
            py: 4,
            radius: 6,
            cursor: "pointer",
            fill: active ? "#2563eb" : "control-off",
            hover: active ? "#1d4ed8" : "hover",
            onPress() {
                zoomRemainder = 0;
                setCoverWidth(preset.w);
            },
        },
        [
            ui.text(preset.label, {
                size: 12,
                weight: active ? "semibold" : "regular",
                color: active ? "#ffffff" : (dark ? "#e6e8ec" : "#1f2329"),
            }),
        ],
    );
}

function refreshButton(folder, listingVersion, dark) {
    return ui.row(
        {
            key: "games-refresh",
            px: 10,
            py: 4,
            radius: 6,
            cursor: "pointer",
            fill: "control-off",
            hover: "hover",
            onPress() {
                selectedPath = null;
                loadFolder(folder, listingVersion || 0, true);
            },
        },
        [
            ui.text("Refresh", {
                size: 12,
                color: dark ? "#e6e8ec" : "#1f2329",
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

    let cover;
    if (game.localCover) {
        cover = ui.image({
            key: `img-local-${game.path}`,
            path: game.localCover,
            w: spec.w,
            h: spec.h,
            radius: spec.radius,
        });
    } else if (game.remoteUrl) {
        cover = ui.box(
            {
                w: spec.w,
                h: spec.h,
                radius: spec.radius,
                fill: cardBg,
            },
            [
                ui.image({
                    key: `img-net-${game.path}`,
                    url: game.remoteUrl,
                    w: spec.w,
                    h: spec.h,
                    radius: spec.radius,
                }),
            ],
        );
    } else {
        cover = ui.col(
            {
                w: spec.w,
                h: spec.h,
                radius: spec.radius,
                fill: cardBg,
                center: true,
                pad: 8,
            },
            [
                ui.text(game.fetching ? "Loading..." : "No cover", {
                    size: 11,
                    color: placeholderInk,
                    textAlign: "center",
                }),
            ],
        );
    }

    return ui.col(
        {
            key: `game-${game.name}`,
            w: spec.tileW,
            pad: 6,
            gap: 5,
            radius: spec.radius,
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
                size: spec.fontSize,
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
    version: "2.0",
    description: "Show game subfolders as a resizable cover grid with automatic Steam and optional SteamGridDB covers",
    permissions: {
        network: [
            "store.steampowered.com",
            "api.steampowered.com",
            "shared.fastly.steamstatic.com",
            "www.steamgriddb.com",
            "cdn2.steamgriddb.com",
        ],
    },
    settings: [
        {
            id: "sgdbApiKey",
            label: "SteamGridDB API key",
            description: "Optional fallback for non-Steam games (steamgriddb.com/profile/preferences/api)",
            secret: true,
        },
    ],
    commands: [
        {
            id: "games",
            label: "Show as games",
            onZoom(delta) {
                applyZoomDelta(delta);
            },
            view(view, folder, listingVersion) {
                const dark = Boolean(view.dark);
                const state = ensureLoaded(folder, listingVersion || 0);
                const spec = coverSpec(coverWidth);
                const fetchingCount = state.games.filter((g) => g.fetching).length;

                let statusLabel = state.status === "error" ? "Error reading folder" : "Loading games...";
                if (state.status === "ready") {
                    const base = `${state.games.length} ${state.games.length === 1 ? "game" : "games"}`;
                    if (fetchingCount > 0) {
                        statusLabel = `${base} • fetching covers (${fetchingCount})...`;
                    } else if (state.needsNetworkPerm) {
                        statusLabel = `${base} • online covers off (Options > Plugins)`;
                    } else {
                        statusLabel = base;
                    }
                }

                const header = ui.row(
                    {
                        w: "full",
                        px: 12,
                        py: 8,
                        gap: 6,
                        align: "center",
                    },
                    [
                        ui.text(statusLabel, { size: 12, color: "text-secondary", grow: 1 }),
                        refreshButton(folder, listingVersion, dark),
                        stepSizeButton("size-minus", "-", coverWidth <= MIN_COVER_W, -ZOOM_STEP, dark),
                        ui.row({ key: "size-value", px: 4, py: 4, align: "center" }, [
                            ui.text(`${spec.w}px`, { size: 12, color: "text-secondary" }),
                        ]),
                        stepSizeButton("size-plus", "+", coverWidth >= MAX_COVER_W, ZOOM_STEP, dark),
                        ...PRESETS.map((p) => presetButton(p, spec.w === p.w, dark)),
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
                    ui.col(
                        {
                            w: "full",
                            grow: 1,
                            minH: 0,
                            pad: 12,
                            scrollY: true,
                        },
                        [
                            ui.row(
                                {
                                    w: "full",
                                    gap: 10,
                                    wrap: true,
                                    align: "start",
                                },
                                state.games.map((g) => gameTile(g, spec, dark)),
                            ),
                        ],
                    ),
                ]);
            },
        },
    ],
};
