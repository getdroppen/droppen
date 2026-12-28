# The product pictures

Every picture of the app that the public sees is taken here: the homepage's
product tour and the download page (`web/public/tour`), the two READMEs
(`docs/readme`) and the social card (`web/public/og.png`). They show the real
app, drawn by the frontend preview (`web/preview`) on the made-up data in this
folder.

## Take them again

```sh
pnpm install --frozen-lockfile
pnpm shots:product
```

That builds the preview, takes all 36 pictures, draws the card and its hash in
`web/index.html`, and notes in `taken.json` what the UI looked like. It takes
about a minute. The repository changes only when all of it has worked. Look at
every picture before you commit them.

It needs Playwright's Chromium and, on Linux, a Chinese font with weights. The
container the pictures have been taken in so far:

```sh
docker run --rm -it -v "$PWD:/repo" -w /repo mcr.microsoft.com/playwright:v1.66.0-noble bash
apt-get update && apt-get install -y fonts-noto-cjk && apt-get remove -y fonts-wqy-zenhei
```

To look at a change first, take a part of the set to a folder of your own:

```sh
pnpm shots:product --shot app-session --lang en --theme light --out /tmp/shots
```

`--shot`, `--lang` (`en`, `zh-CN`) and `--theme` (`light`, `dark`) can be given
more than once; `--skip-build` uses the last build.

## What they show

One story: Claude Code adds rate limiting to an orders API and asks one
question before it goes on. It is written in English and in Chinese (`say()` in
`content.ts`), and a picture has only one of them.

| Picture | Scenario | Shows | Used in |
|---|---|---|---|
| `app-session` | `tour-app` | What needs you on two computers, and the session that asks | Homepage, download page, READMEs, social card |
| `app-split` | `tour-app` | A split screen: Claude Code with a diff and a test run, Codex, the dev server's terminal | Homepage |
| `app-terminal` | `tour-app` | A terminal: `git log` and `npm test` | |
| `cloud-devices` | `tour-devices` | my.droppen.app: the account's plan and devices | |
| `phone-needs-you` | `tour-phone` | my.droppen.app on a phone: what needs you across every device, and the devices below | Homepage, READMEs, social card |
| `phone-session` | `tour-phone` | The question, opened from that list | Homepage, READMEs |
| `security-pair` | `tour-pair` | A phone's QR code, to be let in to the account | |

`TOUR_SHOTS` in `web/src/features/landing/product-tour.tsx` is the list the
build is checked against. How each page is brought into the state its picture
shows (what is unfolded, how far it is scrolled) is `SHOTS` in
`scripts/product-shots.mjs`. The READMEs' frames are the website's own
(`web/preview/readme-picture.tsx`).

## When they are old

The release workflow runs `node scripts/product-shots.mjs --check`, which warns
when most of the files that draw the app have changed since `taken.json`. It
never fails a run.
