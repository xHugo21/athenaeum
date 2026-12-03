# athenaeum.koplugin

Fork of the KOReader sync plugin `koinsight.koplugin`, renamed so it can be installed
alongside upstream on the same device.

- Upstream: <https://github.com/Ko-Insight/KoInsight> (MIT)
- Upstream commit: `dda224061deb697741e0bd41750d444fb1ceaa9f`
- Upstream version at fork point: `0.3.0`

No behaviour has changed yet. This is upstream 0.3.0 with the rename applied, and it is
the baseline the changes in `../PLUGIN_FORK.md` get layered onto.

## Install

Copy the whole `athenaeum.koplugin/` folder into `koreader/plugins/`. Upstream stays put in
`koreader/plugins/koinsight.koplugin/`; the two do not collide and both appear under
Tools in the menu.

Point the fork at a scratch server (`ATHENAEUM_DB=test.db`) rather than the one holding real
reading data, then sync from Athenaeum — Settings → Set server URL.

## The rename

Folder name, module names, settings file, menu key, dispatcher action and log prefix all
changed. Three of those are load-bearing:

| Upstream | Fork | Why |
| --- | --- | --- |
| `upload.lua` etc. via `require("upload")` | `athenaeum_upload.lua` via `require("athenaeum_upload")` | Lua caches modules in `package.loaded` by name for the whole process, so both plugins sharing `"upload"` means whichever loads first hands its module to the other |
| `settings/koinsight.lua`, key `"koinsight"` | `settings/athenaeum.lua`, key `"athenaeum"` | otherwise both plugins read and rewrite one settings file and clobber each other's server URL |
| `menu_items.koinsight`, `koinsight_sync`, `"koinsight"` menu order | `athenaeum` equivalents | duplicate menu key and duplicate dispatcher action |

Also renamed for clarity: the `[KoInsight]` log prefix is `[Athenaeum]`, and the module
tables are `AthenaeumSettings` / `AthenaeumUpload` / `AthenaeumDbReader` /
`AthenaeumAnnotationReader`.

Two upstream defects were fixed because they break co-existence rather than out of taste:
`get_headers`, `render_response_message`, `send_device_data`, `send_statistics_data`,
`send_book_annotations`, `bulk_sync_all_books`, `response_not_valid` and `get_md5_by_id`
were globals, so the second plugin to load replaced the first one's copies — our changes to
`get_headers` would have been silently undone. They are now `local`. Same for the stray
global `message` assignment in the error path of `performSyncOnSuspend`.

`G_reader_settings` key `device_id` is deliberately shared with upstream: it is KOReader's
own identifier for the device, and both plugins reporting the same one is correct.

## Updating from upstream

Re-apply the rename table above to the new upstream file, do not merge blindly. Watch for
new modules: any new file needs the `athenaeum_` prefix and a matching `require`, or the
two plugins will share it through `package.loaded`.

