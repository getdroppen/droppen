/** The route contribution for `subpath`, by longest prefix; `""` matches everything. */
export function matchRoute<R extends { path: string }>(routes: readonly R[], subpath: string): R | undefined {
  const clean = subpath.replace(/^\/+|\/+$/g, "");
  return routes
    .map((route) => ({ route, path: route.path.replace(/^\/+|\/+$/g, "") }))
    .filter(({ path }) => path === "" || clean === path || clean.startsWith(path + "/"))
    .sort((a, b) => b.path.length - a.path.length)[0]?.route;
}

/** `<input type=file>`; resolves `null` when the picker is dismissed. */
export function openFile(accept: string[]): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = accept.join(",");
    input.style.display = "none";
    let settled = false;
    const finish = (file: File | null) => {
      if (settled) return;
      settled = true;
      input.remove();
      resolve(file);
    };
    input.addEventListener("change", () => finish(input.files?.[0] ?? null));
    input.addEventListener("cancel", () => finish(null));
    document.body.appendChild(input);
    input.click();
  });
}
