// pr-status: shows the pull request for the focused worktree's branch as a tree.
//
// The branch comes from the daemon (`git.status`, needs `git.read`). PR data comes
// from a JSON fixture named by $MMUX_PR_FIXTURE (`{"<branch>": Pr}`), so the example
// and its tests need no network. A real plugin would query its forge here (`net`).
import { readFileSync } from "node:fs";
import { Plugin } from "./mmux-sdk.mjs";
const VIEW = "pr-status.panel";
function loadPrs() {
    const path = process.env.MMUX_PR_FIXTURE;
    if (!path)
        return {};
    return JSON.parse(readFileSync(path, "utf8"));
}
async function branchOf(ctx, plugin) {
    if (!ctx.worktree)
        return null;
    const st = await plugin.call("git.status", { worktree: ctx.worktree });
    return st.branch ?? null;
}
const checkIcon = { success: "check", failure: "x", pending: "dot" };
const reviewIcon = { approved: "check", changes_requested: "x", commented: "bubble" };
function prTree(branch, pr) {
    const refresh = { command: "pr-status.refresh", title: "Refresh" };
    if (!branch)
        return { kind: "tree", actions: [refresh], items: [{ id: "none", label: "No worktree selected" }] };
    if (!pr)
        return {
            kind: "tree",
            actions: [refresh],
            items: [{ id: "none", label: `No pull request for ${branch}`, icon: "branch" }],
        };
    const passed = pr.checks.filter((c) => c.status === "success").length;
    const checks = {
        id: "checks",
        label: "Checks",
        badge: `${passed}/${pr.checks.length}`,
        expanded: true,
        children: pr.checks.map((c) => ({
            id: `check:${c.name}`,
            label: c.name,
            description: c.status,
            icon: checkIcon[c.status],
        })),
    };
    const reviews = {
        id: "reviews",
        label: "Reviews",
        badge: String(pr.reviews.length),
        expanded: true,
        children: pr.reviews.map((r) => ({
            id: `review:${r.author}`,
            label: r.author,
            description: r.state.replace("_", " "),
            icon: reviewIcon[r.state],
        })),
    };
    return {
        kind: "tree",
        title: `PR #${pr.number}`,
        actions: [refresh, { command: "pr-status.open", title: "Open", args: { url: pr.url } }],
        items: [
            {
                id: "pr",
                label: `#${pr.number} ${pr.title}`,
                description: `${pr.state} · ${pr.author} → ${pr.base}`,
                icon: "pr",
                expanded: true,
                action: { command: "pr-status.open", args: { url: pr.url } },
                children: [checks, reviews],
            },
        ],
    };
}
const plugin = new Plugin()
    .view(VIEW, async ({ context }, p) => {
    const branch = await branchOf(context, p);
    return prTree(branch, branch ? loadPrs()[branch] : undefined);
})
    .command("pr-status.open", async ({ args, context }, p) => {
    // The daemon may be remote, so the app opens the URL; we just resolve it.
    let url = args?.url;
    if (!url) {
        const branch = await branchOf(context, p);
        url = branch ? loadPrs()[branch]?.url : undefined;
    }
    if (!url) {
        p.notify("warn", "No pull request for this worktree");
        return { open_url: null };
    }
    return { open_url: url };
})
    .command("pr-status.refresh", (_, p) => {
    p.viewUpdate(VIEW);
    return null;
})
    .onEvent("git.changed", (_, p) => p.viewUpdate(VIEW))
    .onEvent("worktree.changed", (_, p) => p.viewUpdate(VIEW));
await plugin.run();
process.exit(0);
