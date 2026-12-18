# Fonts

Self-hosted for the app and the public pages; no request leaves for a font
service.

| File | Family | Version | Weights | Characters |
| --- | --- | --- | --- | --- |
| `Inter-Latin.woff2` | Inter | 4.001 | 100–900 (variable) | Latin |
| `Inter-LatinExt.woff2` | Inter | 4.001 | 100–900 (variable) | Latin Extended |
| `JetBrainsMono-Latin.woff2` | JetBrains Mono | 2.211 | 100–800 (variable) | Latin |
| `JetBrainsMono-LatinExt.woff2` | JetBrains Mono | 2.211 | 100–800 (variable) | Latin Extended |
| `IBMPlexSansSC-Regular.woff2` | IBM Plex Sans SC | 1.000 | 400 | CJK |
| `IBMPlexSansSC-SemiBold.woff2` | IBM Plex Sans SC | 1.000 | 600 | CJK |

Sources, all under the SIL Open Font License 1.1:

- Inter, from [rsms/inter](https://github.com/rsms/inter): the Google Fonts
  build as packaged by Fontsource, `@fontsource-variable/inter` 5.3.2
  (`files/inter-latin-wght-normal.woff2` and
  `files/inter-latin-ext-wght-normal.woff2`). Licence: `OFL-Inter.txt`.
- JetBrains Mono, from
  [JetBrains/JetBrainsMono](https://github.com/JetBrains/JetBrainsMono): the
  same way, `@fontsource-variable/jetbrains-mono` 5.3.1
  (`files/jetbrains-mono-latin-wght-normal.woff2` and
  `files/jetbrains-mono-latin-ext-wght-normal.woff2`). Licence:
  `OFL-JetBrainsMono.txt`.
- IBM Plex Sans SC, from [IBM/plex](https://github.com/IBM/plex). Licence:
  `OFL-IBMPlex.txt`.

The files are copied unchanged. Their `unicode-range` in `../index.css` is the
one Fontsource publishes with them, so a page downloads only the files its
text uses.
