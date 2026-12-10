# Walkup patches for AppFlowy Web

These patches restyle AppFlowy Web, the wiki's browser app, to match the
Walkup studio apps. They apply in order to upstream AppFlowy Web at tag
`0.20.15`:

```bash
git clone --branch 0.20.15 https://github.com/AppFlowy-IO/AppFlowy-Web.git
cd AppFlowy-Web
git am ../path/to/docker/web/patches/*.patch
```

| Patch | What it changes |
| --- | --- |
| `0001` | Foundations (colours, type, square corners, lists, callouts, dark mode) and the shell (sidebar, top bar, page header, account block). |
| `0002` | Databases: Status and Tags fields, five option tones, board columns and cards, mono numbers and dates. |

Not wired in yet: `docker/web/Dockerfile` does not apply these patches, and
`docker-compose.yml` still runs the stock `appflowyinc/appflowy_web` image.
