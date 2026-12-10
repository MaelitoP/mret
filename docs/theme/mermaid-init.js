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
    const fontFamily = getComputedStyle(document.documentElement).fontFamily;
    const gray = {
        darkMode: true,
        background: "#1b1b1b",
        primaryColor: "#222222",
        primaryTextColor: "#c8c8c8",
        primaryBorderColor: "#555555",
        lineColor: "#888888",
        edgeLabelBackground: "#1b1b1b",
    };
    mermaid.initialize({
        startOnLoad: false,
        theme: dark ? "base" : "neutral",
        themeVariables: { ...(dark ? gray : {}), fontFamily },
        flowchart: { wrappingWidth: 420 },
    });
    await mermaid.run();
})();
