const oe = require("@openexplorer");

function joinPath(base, rel) {
    const sep = base.startsWith("/") ? "/" : "\\";
    const cleanBase = base.endsWith("/") || base.endsWith("\\") ? base.slice(0, -1) : base;
    const cleanRel = sep === "\\" ? rel.split("/").join("\\") : rel;
    return cleanBase + sep + cleanRel;
}

module.exports = {
    name: "Flatten",
    version: "1.0",
    description: "Move files from subfolders into the current folder with confirmation",
    commands: [
        {
            id: "flatten",
            label: "Move files from subfolders here",
            async run(folder) {
                const entries = await oe.walk(folder);
                const paths = entries
                    .filter((entry) => entry.path.includes("/"))
                    .map((entry) => joinPath(folder, entry.path));
                if (paths.length === 0) {
                    return;
                }
                await oe.move(paths, folder);
            },
        },
    ],
};
