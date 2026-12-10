(async () => {
    const blocks = document.querySelectorAll("code.language-mermaid");
    if (blocks.length === 0) {
        return;
    }
    const { default: mermaid } = await import(
        "https://cdn.jsdelivr.net/npm/mermaid@12.4.1/dist/mermaid.esm.min.mjs"
    );
    for (const code of blocks) {
        const pre = code.parentElement;
        pre.textContent = code.textContent;
        pre.classList.add("mermaid");
    }
    const classes = document.documentElement.classList;
    const dark = ["coal", "navy", "ayu"].some((theme) => classes.contains(theme));
    mermaid.initialize({
        startOnLoad: false,
        theme: dark ? "dark" : "neutral",
        flowchart: { wrappingWidth: 420 },
    });
    await mermaid.run();
})();
