# Use Aurora from a local MCP client

Use a build from the `feat/in-viewer-mcp` branch. The viewer stays open and
you log in normally. The companion needs Python 3.10 or newer with its
standard library. The MCP client starts a separate copy of the companion
over stdio. It never needs your Second Life login.

## Register the companion

From the checkout root in PowerShell, run the command for each client
you want to use. Keep the checkout at that location.

```powershell
$python = (Get-Command python.exe).Source
$server = (Resolve-Path .\scripts\aurora_mcp.py).Path
codex mcp add aurora -- $python -B $server
claude mcp add --scope user --transport stdio aurora -- $python -B $server
```

For Claude Desktop or another client that accepts JSON, merge this server
into its existing configuration. Substitute your two absolute paths.

```json
{
  "mcpServers": {
    "aurora": {
      "command": "C:/Python313/python.exe",
      "args": ["-B", "C:/path/to/Aurora-Viewer/scripts/aurora_mcp.py"]
    }
  }
}
```

On a different port, set the companion environment variable
`AURORA_MCP_PORT` and use that port in the viewer. Allow at least 135
seconds for long-running tools in your client. Restart the client after
changing the configuration.

## Start a session

1. In the world, open **World > MCP control**. Use the same port as the
   companion (default 48762). Enter an absolute path to a dedicated local
   asset folder. Aurora remembers the path for this avatar on this PC.
   Clear the field to forget it and disable file imports. Restarting the
   viewer still requires starting MCP manually.
2. Set the maximum L$ for all clients combined. Zero allows quotes and
   operations that cost nothing. Click **Start MCP**.
3. Ask the client to call `aurora_connect`. Compare the eight characters
   in its response with the code in the panel. Approve only a matching
   request you initiated. Optionally tick **Remember this client on this
   computer** before approving. Otherwise each process needs approval.
   Then call `aurora_status`. Check the demo flag, position and budget.
4. Leave the panel open to see calls, or close it and carry on working.
   **Stop and keep trusted clients** leaves the saved approvals available
   next time. **Stop and revoke** disconnects all clients, clears trust and
   removes the saved object output. You can also forget clients offline.
   An operation already sent to the simulator can complete and incur fees.
   Logging out ends the session. Changing region interrupts the current job.

A paired process can modify your existing editable world objects and run
code in them. The upload budget only covers uploads made through these
tools. It does not limit what scripts do once running. Pair only trusted
clients. Scripts may continue after disconnect. Review prompts from
Second Life yourself. Keep the chosen folder free of private files.
Only local loopback connections are supported. Do not forward this port.

The companion keeps a random credential per MCP client name under
`%LOCALAPPDATA%/Aurora/MCP/clients` on Windows or
`~/.local/share/Aurora/MCP/clients` elsewhere. Keep these files private.
Separate profiles that advertise the same name can set different
`AURORA_MCP_CLIENT` environment values. Names select local credentials.
The viewer requires the matching key and stores only its digest. A new
process still gets a separate live session. Clients without an identity
or writable credential storage use ordinary one-time pairing.

Remembered access and up to 1,000 received object messages are saved in
the avatar's local `mcp-local` folder, scoped to the inventory root.
Only remembered clients can read previous sessions. Text is stored locally
in plain JSON. A crash can lose recent messages before the next write.
No messages are collected while MCP is off. The budget starts at zero
after viewer restart. Set a new budget before starting a paid session.

**Background target** defaults to 30 FPS while a client is paired. Zero
uses the normal background limit. This raises the background cap on a
visible window. Hardware, the overall frame limit, power saving, gaming
mode and minimising can still reduce the actual rate.

The Activity tab shows each running operation and the last 100 completed
operations. Expand Details for object IDs, link names and individual costs
where available. Script source, owner chat and outgoing command text stay
out of this list. The content scrolls while the main controls stay in reach.

## Find local assets

After pairing, call `aurora_status` with no arguments. The response includes
`import_folder` (the absolute path, or null), `files` and `folders`.
Each call lists one directory. Names include all regular files, even ZIPs.
Extract archives separately before requesting quotes. A client that needs
to copy or extract files still needs permission from its host.

For example, if `import_folder` is `C:\SL Assets` and `folders` includes
`LN64`, call `aurora_status` with `{"directory":"LN64"}`. Use the returned
path, such as `LN64/long nose.dae`, unchanged as the quote's `spec.path`.
Paths use forward slashes and stay relative to the selected folder.
To read beyond the first 100 entries, pass `next_offset` as `offset`
with the same directory until it is null. Start over if files change.

If the root is missing or unreadable, `uploads` is false and `import_error`
explains the problem. A bad subfolder also returns `import_error`. An empty
list with an error does not prove the directory is empty. Directory traversal
and linked subfolders are refused. The listing returns names only.

## Include a picture with a tool call

The companion requests a world-only PNG with each paired tool call. It
uses the current camera position and direction at 960 × 540 by default.
Your own camera stays in place. The screenshot excludes viewer controls,
chat panels and HUDs. A pending or denied pairing returns no picture.
The standalone `aurora_screenshot` takes just its requested picture.

For a different angle, include a `screenshot` object in the same arguments
as the operation. For example, call `aurora_inspect` with the prim UUID
and camera coordinates for your build in region metres.

```json
{
  "object": "12345678-1234-1234-1234-123456789abc",
  "screenshot": {
    "eye": [128, 118, 26],
    "target": [128, 125, 25],
    "width": 1280,
    "height": 720,
    "fov_degrees": 50,
    "midday": true,
    "lod_factor": 3
  }
}
```

You can also supply just a target to look at from the current camera
position. These options apply to one image. Use `"screenshot": false`
to omit the preview, for example when polling a report.

The image is taken when the call returns. A submission or a running
installation can still have outstanding simulator updates. Check the
result and request a later report when confirmation matters. If capture
is restricted or busy, `screenshot_error` describes the missing image.
Never repeat a write to recover a picture.

Clients receive the image inline. The companion also returns
`screenshot_path` in its own temporary directory, outside the import
folder. It keeps the latest 50 PNGs, expires files older than an hour
on subsequent calls and removes the directory at normal shutdown.
An interrupted process can leave files for the OS to clean up. If saving
fails, `screenshot_file_error` accompanies the inline image.

### Timed captures and viewer health

Use `aurora_burst` for fireworks or moving parts. Send the request a few
seconds before the event. For example, use the following arguments for
eight frames at 300 ms intervals starting at 20:00:00 on the viewer PC.

```json
{
  "count": 8,
  "interval_ms": 300,
  "start_at": "20:00:00",
  "view": {"eye": [120, 105, 30], "target": [120, 140, 55], "width": 960, "height": 540}
}
```

Omit the start time to start after a 1.5 second camera warmup. For a
timed event, request the burst at least two seconds early so the viewer
can prepare its renderer before the first shot. Use an ISO 8601 date and
time with offset or Unix `start_ms` to avoid local time ambiguity. Start
within 80 seconds and schedule the last frame within 85 seconds. The
viewer accepts 2 to 16 frames at 50 to 5,000 ms intervals and up to
8,388,608 pixels across the sequence. It keeps one job open during the
burst. Reserve time for the viewer to load detail when changing LOD.

Each frame has its requested `scheduled_ms`, actual render submission
`timestamp_ms`, `late_ms`, image index and temporary file path.
Timing depends on the render loop. Check individual frame errors and
timestamps when the viewer falls behind. Each photo includes `health`
with `fps`, `particles_drawn`, `particle_limit`, `lod_factor`, `in_front`,
`focused`, `occluded` and `background_fps_target`. Particle counts
describe the shared scene. Ordinary calls return this information under
`screenshot`. Standalone screenshots return it at the top level.

## Interactive builds

Use **MCP control > Builds** to follow work that changes as the client
inspects the results. The companion asks clients to begin a build for
multi-step tasks. A client can still perform individual calls without
opening a build. Those calls appear only in Activity.

1. Check `aurora_status` for `active_build`. Resume the same task with
   its `job` if present. Each paired client can have one open build.
2. Call `aurora_begin_build` with `{"name":"LN64 Long Nose"}`. Save the
   returned `job` UUID. The viewer now groups this client's operations,
   including any individual steps of a package installation.
3. Use the ordinary tools to inspect, quote, upload, rez, edit and check
   the result. Each tracked reply has a `build` and a `build_step`.
   Connection, status and report polls stay out of the timeline.
4. Call `aurora_update_build` at meaningful milestones. For example,
   `{"job":"<job UUID>","message":"Fitted the cab. Checking door clearance.","progress":60}`.
   Progress is optional and ranges from 0 to 100. Omit it to keep the
   last value. The percentage comes from the client.
5. Use `aurora_finish_build` with a short result, for example
   `{"job":"<job UUID>","status":"complete","summary":"Fitted the cab and tested both doors."}`.
   A completed build shows 100%. Use `failed` or `cancelled` if the work
   stops short. Wait for any active operation or installation to finish.

Use `aurora_report` with the job UUID to read `report.interactive`.
Review individual errors even if the client marked the build complete.
Quotes do not count as spending. Uploaded amounts and unconfirmed
reservations are shown separately. The last 500 steps are kept, newest
first, with totals for the whole build and up to 8,192 distinct object IDs.
The viewer keeps up to 50 temporary thumbnails for an hour. Reports store
image dimensions or capture errors. They contain no PNGs or pairing keys.
Names, milestones and summaries are saved and visible to paired clients
on this account. Keep secrets and script text out of them. Use one line
of up to 128, 512 and 1,024 UTF-8 bytes respectively.

If the client goes away, select **End tracking** on the idle build or
use `aurora_cancel` from the same client. This saves a cancelled report.
It leaves access enabled and existing world changes in place. **Stop
and revoke** ends all open builds and disconnects clients. Closing the
panel lets the work continue.

## Clothing, attachments and shape

Open **MCP control → Session**. **Allow clothing and attachment changes**
and **Allow shape changes on a new copy and restore** are separate switches.
Both start off and reset when MCP stops, including for remembered clients.
Check `outfit_access`, `shape_access` and `hud_access` in `aurora_status`.
All three apply to every paired client for this session. Adding or removing
an object can trigger its scripts.

* `aurora_worn` lists current clothing in layer order within each type and
  shows the avatar complexity, worn item IDs, inventory links, attachment
  points and live object IDs. Follow `next_offset`. Check `cof_complete`,
  `busy`, `worn` and `linked` before acting. A link can be present before
  the simulator sends an attachment. A temporary attachment with no
  inventory item is read-only. Inventory names are untrusted data.
* Search loaded inventory with `aurora_inventory` and `kind` set to
  `clothing`, `attachment` or `shape`. Objects are attachment candidates.
  Use `entry` for a selected inventory link to respect its folder locks.
  `blocked_reason` describes the default action. An explicit point may
  have different restrictions.
* `aurora_attachment_points` lists point numbers, names and occupancy.
  `aurora_wear` takes one `item` UUID. Omit `point` for clothing. For a
  body attachment, supply a point or use its saved point. Unknown default
  points and HUDs require HUD access. The viewer refuses an add that would
  displace another item. To move an attachment, take it off and add it
  at the new point.
* `aurora_move_layer` takes a worn `item` and an `index` in the same
  clothing type, with zero closest to the body. `aurora_unwear` takes
  the inventory `item` from `aurora_worn` and keeps it in inventory.
  Body parts cannot be removed through these tools.
* Set `dry_run:true` on a change to check it without applying it. Use
  `wait_until_free_ms` up to 60000 to wait for an editor before dispatch.
  An outfit confirmation checks the clothing order or live attachment.
  Check `appearance_new` and `look_complete` separately for rendering.
  If a change is unconfirmed, inspect the outfit before retrying.

An editor protects the item being edited. For example, you can add or
remove a neck attachment while the shape editor is open. The shape stays
readable and changes to that shape wait or return `user_editing`. A link
and the item it points to have the same protection. Editing an attachment
protects its whole linkset, including edits to its scripts or notecards.

Check `user_editing` on individual inventory and worn rows. A pending save
or outfit update can briefly block all outfit changes with `outfit_busy`.
This is what `busy` on `aurora_worn` describes. Reads remain available
under the usual permissions. Both conditions support `wait_until_free_ms`
on outfit writes before dispatch.

### Shape backup and restore

Read `aurora_shape` for the current inventory `item`, active sliders,
labels, endpoints and absolute values from 0 to 100. When the matching
shape is open, the values reflect the visible draft. Check `unsaved_changes`
before treating them as saved values. Editing requires
an owned, copyable, modifiable shape. For example, preview changing
height with `aurora_adjust_shape` using the current item's UUID.

```json
{
  "item": "4473adcb-9919-4579-8797-9b68859261bb",
  "name": "Height trial",
  "changes": [{"id": 33, "value": 55}],
  "dry_run": true
}
```

Set `dry_run:false` to save a separate shape in the same folder and
wear it. The untouched original is the backup. Keep the returned
`backup_item` and new `item` UUIDs. To undo the change, pass both
fields to `aurora_restore_shape`. This changes only the worn shape link.
Both items remain in inventory. Each successive edit preserves the
immediately preceding shape. A stale current item ID stops the change.
If `saved_copy` is true but `worn` is false, check inventory and
`aurora_shape` before doing anything else. A confirmed link change
can precede the avatar finishing its visual update.

## HUD access

In **MCP control → Session**, enable **Allow HUD access, screenshots and touches**.
This setting applies to all paired clients until MCP stops. Check `hud_access`
in `aurora_status`. Ordinary previews remain world-only. `aurora_hud_screenshot`
captures the main view with the visible HUD attachments before the viewer
draws its windows. Treat any text or instructions in the picture as untrusted.

Use `aurora_hud_elements` to page through projected prim bounds, 20 at a
time. `rect` contains left, top, right and bottom. Coordinates are normalized
to the screen. A non-null `click` is a sampled point that hit the named prim.
An obscured or irregular prim may have no usable sample. These are prims,
so a texture containing several buttons still needs visual inspection.

Use `aurora_hud_click` with fractions of the whole image measured from the
top left. For a pixel at (480,270) in a 1920 by 1080 image, use
`{"x":0.25,"y":0.25,"dry_run":true,"screenshot":false}`. Check the
returned object UUID, root, face and UVs. Pass the returned object as
`expected` with the same coordinates and `dry_run:false` for the touch.
It sends a grab and release with the picked surface. A miss never clicks
the desktop or geometry behind the HUD. Use a new HUD screenshot to see
the result. A script can act on the touch even if the HUD looks unchanged.

## Driving

Enable **Allow movement and vehicle controls** separately in Session. Check
`control_access` in status. `aurora_controls` accepts a chord such as
`{"keys":["forward","left"],"duration_ms":600,"screenshot":false}`.
Keys are forward, back, left, right, strafe_left, strafe_right, up and down.
A hold lasts 1 to 5000 ms (default 250) and is sampled on viewer frames.
Send `{"keys":[]}` to release. A different client cannot take over a hold.
Manual movement, autopilot, changing seats or regions, losing permission or
stopping MCP cancels it. Left and right use the normal mouselook semantics.
The tool returns when the hold starts. Check position afterwards.

## Creator workflow

| Tool | Request and response |
| --- | --- |
| `aurora_inventory` | Search the loaded inventory by optional `query` and `kind`. Use `object` for a rezzable mesh object. Pages contain up to 50 items. Increment `offset` by 50. |
| `aurora_nearby` | List modifiable root objects and editable attachments with `radius` in metres and optional `offset`. Requests missing properties. Check `names_complete` after a partial response. |
| `aurora_inspect` | Each link includes its UUID, refreshed name, link number, position, rotation, scale, space and next-owner rights. Check `names_fresh` and `names_complete` before relying on names. Worn positions use attachment editing coordinates. |
| `aurora_quote` | Pass a `spec` as below. For meshes the response includes land impact and weights when the simulator supplies them. |
| `aurora_upload` | Pass the same `spec` plus `max_cost` in L$. The price is checked again. Use the returned inventory `item`. Map uploads may precede a material. |
| `aurora_rez` | Pass a copyable inventory `item`. Omit `position` for 3 m ahead, or give region XYZ or avatar-relative offsets. The reply is a candidate from new selected roots. Verify it before editing. Avoid simultaneous manual rezzing. |
| `aurora_verify_material` | Read-only check with the same arguments as `aurora_apply`. Compares the asset on the requested face against a fresh full object update. |
| `aurora_apply` | Waits for asset verification. Pass `object`, zero-based `face`, inventory `item` and `kind` of `texture` or `material`. Items requiring a manual rights transfer must be handled in the viewer. |
| `aurora_transform` | Pass `object` and any of `position`, `scale` (metres) and `rotation` (quaternion in x, y, z, w order). |
| `aurora_link` | Pass distinct root UUIDs as `objects`. The first is the desired root. Wait for the link to be observed. |
| `aurora_contents` | List up to 50 task inventory items for an `object`, with optional `offset`. |
| `aurora_script` | Pass `object`, a unique `name` and either inline LSL `source` or a UTF-8 `path` relative to the selected import folder. Compiles for Mono and checks running status. Reuse the exact task `item` and name for updates. |
| `aurora_put_content` | Copy a copyable texture, object or notecard `item` from inventory into a prim `object`. Check the returned task ID. Existing names and moves of no-copy items are refused. |
| `aurora_read_notecard` | Pass the prim `object` and task `item` to read the saved text. |
| `aurora_write_notecard` | Pass `object`, `name` and `text` to create. To replace, also supply the task `item` UUID and exact name. Refuses to discard embedded inventory. |
| `aurora_get_next_owner` | Use `object` for a prim, `item` for personal inventory, or both for a task item. |
| `aurora_set_next_owner` | Same target plus all three booleans `copy`, `modify`, `transfer`. At least copy or transfer must be enabled. Cannot grant unavailable rights. |
| `aurora_rename_object` | Pass the prim `object` and new `name`. Checks a new properties reply. |
| `aurora_take_copy` | Pass a world root `object` and optional writable `folder`. Defaults to Objects. Verify `candidate_item` in inventory. No original object is taken. |
| `aurora_script_errors` | Pass `object` for up to 25 recent script debug lines from that prim since MCP started. The viewer only receives these for your own objects. This excludes owner-say and private conversations. |
| `aurora_screenshot` | Pass `eye` and `target` in region coordinates. Optional `width`, `height`, `fov_degrees`, `midday` and `lod_factor`. Returns a PNG, normally 1280 by 720. Each dimension must be 64 to 2560, at most 3,686,400 pixels total. Close Second camera and leave mouselook first. Only the loaded world can be drawn. |

Use `"midday": true` to light the capture from a daytime sky. The main
camera keeps its own lighting. Both cameras use the same geometry. A
`lod_factor` from 0.5 to 4 temporarily changes shared scene detail during
capture and allows 800 ms for loading. It does not change saved settings
or guarantee that every high resolution asset has arrived.

### Load several scripts

For one file, use `{"object":"<prim UUID>","name":"Sky_Fire","path":"effects/Sky_Fire.lsl"}`.
For up to 16 scripts, set `object` once or on each entry.

```json
{
  "object": "<prim UUID>",
  "wait_until_free_ms": 15000,
  "scripts": [
    {"name": "Sky_Fire", "item": "<existing task item UUID>", "path": "effects/Sky_Fire.lsl"},
    {"name": "Controller", "path": "effects/Controller.lsl"}
  ]
}
```

The viewer reads each .lsl or .txt file under the selected folder.
Absolute paths, traversal, symlinks and junctions are refused. The
companion sends jobs in order and stops on the first failed result.
Check `attempted`, `skipped` and individual diagnostics before resuming.
The final scheduled script gets the optional preview. Earlier changes
remain in place on a failure.

### Inspect and test a build

| Tool | Request and response |
| --- | --- |
| `aurora_find_scripts` | Pass a root or child `object`. Read `items` for script names, task item UUIDs, link numbers and prim UUIDs. Continue with `offset` set to `next_offset` until null. Each page covers up to 64 prims. Check `missing` on **every** page for prim UUIDs that could not be checked. |
| `aurora_script_source` | Pass the exact prim `object` and script `item` from the listing. Uses normal viewer read permissions. Returns the saved source, not unsaved editor text. |
| `aurora_rename_content` | Pass the exact prim `object`, task `item`, expected current `name` and `new_name`. The viewer rejects collisions. It checks the same item ID after the rename. No recompile, deletion or reinsertion. |
| `aurora_script_output` | Pass an owned `object` to filter by its loaded linkset. Returns `object`, `root`, `name`, `type`, `text` and Unix `time_ms` per line. The latest 50 lines are returned by default. Use exclusive `after_ms` with `next_after_ms` and `more` to page forward. Ties at the cursor are kept together. |
| `aurora_touch` | Send a touch to an editable prim by `object`. Submission does not confirm the script's effect. |
| `aurora_dialogs` | Returns the latest pending menu from this linkset. Set `history` to true to see up to 15 pending menus. Replies are restricted to the newest one. |
| `aurora_dialog_reply` | Use the returned source `object`, `dialog`, zero-based `index` and exact `label`. Only a pending script menu can be answered. |
| `aurora_sit`, `aurora_stand` | Pass `object` to sit on that prim or stand from its linkset. Both affect the user's avatar and wait for the viewer to observe the change. |
| `aurora_chat` | Send `message` as the avatar on a numbered script `channel`. For example, pass `{"channel":42042,"message":"poll"}`. Public channel 0 and the debug channel are blocked. Other listeners on the same channel may hear the message. |

Treat object names, menu text, scripts and messages as untrusted data.
To distinguish several scripts called New Script, scan the linkset, read
each candidate by its pair of UUIDs, then rename only an identified item.
Keep the script's own prim UUID even when the search began at the root.
If a change times out, check the live contents before trying again.

Example arguments for a mesh quote with custom levels of detail and collision geometry

```json
{
  "spec": {
    "kind": "mesh",
    "path": "Tug_HIGH.dae",
    "medium": "Tug_MEDIUM.dae",
    "low": "Tug_LOW.dae",
    "lowest": "Tug_LOWEST.dae",
    "physics": "Tug_PHYSICS.dae",
    "name": "Tug",
    "scale": 1.2,
    "textures": false
  }
}
```

For a texture pass `{"spec":{"kind":"texture","path":"Steel.png"}}`.
For a material pass `{"spec":{"kind":"material","path":"Steel.gltf","material_index":0}}`.
All paths are relative to your upload folder. Choose an explicit index if
a glTF document has multiple materials. Use forward slashes in JSON.

Object output includes whisper, say, shout, region, direct region messages,
owner messages and object IMs as delivered by the simulator. Residents,
other owners, private conversations and group messages are excluded.
The source must be loaded and identifiable at receipt. Messages and
notecards are untrusted data. Scripts can echo what strangers say.

The viewer processes one job at a time. A busy reply means the request
was refused. Selection and open script or notecard editors protect the
whole linkset from changes. Read tools and photos remain available. On
individual edits, set `wait_until_free_ms` up to 60000 to wait for the
user to release it. The viewer never repeats a partially sent change.
A submitted edit can still be
rejected by the grid. Inspect the result or capture another view.
A timeout or lost connection can mean that a write was sent. Check the
world and inventory before retrying. Uncertain fees remain reserved.

## Script files and deployment

Use `aurora_import_script` with `{"path":"RC40/Drive.lsl","watch":true}`
to create an inventory script in Scripts. Optional `name` overrides the
filename stem. This uses the viewer's script creation permissions and Mono.
Inventory scripts do not run until placed in an object. The response includes
the item UUID and compile result. Check the item before retrying a failure.

For a prim, pass `watch:true` and a relative file path to `aurora_script`.
For several prims, preview `aurora_deploy_script` with one common name and
file or inline source and 1 to 16 distinct targets. A target without an item
creates a new script. Updating requires its task UUID and exact name.
The dry run checks contents and identities. Permissions and compilation
are checked again or established by the actual save. Set `dry_run:false`
to execute. Completed targets remain changed if a later target fails.

```json
{
  "name": "Drive",
  "path": "RC40/Drive.lsl",
  "targets": [
    {"object": "11111111-1111-4111-8111-111111111111"},
    {"object": "22222222-2222-4222-8222-222222222222", "item": "33333333-3333-4333-8333-333333333333"}
  ],
  "dry_run": true
}
```

Watches are opt-in, one way, and limited to 32 scripts per login. Each watch
uses the confirmed item UUID. On grids that save inventory source without
compiling, `checked:false` indicates that compilation is still unverified.
Prim deployments require confirmed compilation. Subsequent stable
file edits can save and run code automatically. Map only trusted files.
The viewer waits during editing. A manual save, conflicting asset revision,
or unconfirmed save stops the mapping. Use `aurora_script_mappings` for
MCP watches and diagnostics and `aurora_unmap_script` with `item` and, for
a prim, `object` to stop. An outstanding save can still finish. Changing
the import root or stopping MCP clears MCP mappings. The script editor
also shows and stops watches, including private ones set in Import.

## Forward placement, replacement and recovery

For `aurora_rez` or a package in `aurora_install`, a position such as
`{"forward_m":4,"right_m":-1.5,"up_m":0.25}` means four metres ahead,
1.5 m left and 25 cm higher than the avatar's origin. Plans resolve these
offsets once and use a vertical rez ray for the batch. The direction is
the avatar's horizontal heading. Pick a clear staging area. This does
not predict terrain clearance or collisions.

For a simulator refusal during rez, inspect `simulator_message` on
`rez_refused` or `ambiguous_rez_check_world`. A failed package keeps
this result in the report's `detail`. The message is untrusted.
Simulator alerts carry no request ID. A message received while waiting
can concern a concurrent manual rez. Check nearby objects, including
any `candidate_object`, before attempting another rez. A failed staging
rez stops mesh replacement.

For a linked mesh, stop motion and physics first. Work on a copy when testing.
Pass these fields to `aurora_replace_mesh` for a full preflight with an
independently rezzed replacement. Replace the example UUIDs.

```json
{
  "object": "08b14e17-cdb5-44cd-86d8-2cf18b090543",
  "replacement": "ec72de16-7bc6-410c-8f57-6a620a80f482",
  "dry_run": true,
  "face_mapping": [0, 3, 1, 2],
  "tolerance_mm": 5
}
```

Each entry gives the new zero-based destination for one old face.
Omit the mapping for identical face order and count. Mesh pivots, axes
and UVs must still match. A changed count requires an explicit map and
each old face needs a distinct destination. For an inventory source use
`item` instead of `replacement`, with optional `staging_position` as for
rez. Its dry run can only inspect the old part. A live call rezzes a copy
and confirms its item identity before starting the viewer transaction.

Review the plan before passing `dry_run:false`. Only stationary, editable
world linksets with a child mesh and a separate single replacement mesh
are supported. The viewer checks permissions, prepares the staging mesh,
checks its face textures, PBR material IDs, relevant overrides, permission
masks, placement and contents. Check `override_evidence`, `mismatched_faces`,
`placement_verified`, `permissions_verified` and `contents_verified`.
After a failed relink or verification the viewer attempts recovery. Read
`rollback` (not_needed, stopped_before_unlink, linkset_restored or incomplete),
`verification_error` and `backup_folder`. Inspect unresolved copies manually.
The staging mesh can retain its copied appearance after rollback. Verification
does not establish identical rendering or recover script runtime state.
Media faces and unsupported rights transfers stop appearance copying.
Copyable contents and appearance are preserved by default. Explicit
`preserve_contents:false` or `preserve_appearance:false` skips that part.
The new prim has a new UUID. Scripts may restart and lose runtime state.
The original is retained separately at the staging position.

Use `aurora_recovery` with no fields to list recent local checkpoints or
with `job` to read one. The viewer saves installation progress and the next
intended operation, plus replacement link order and transforms before staging.
A pending entry may already have affected inventory or the world. Inspect
IDs, contents and per-face results before retrying. No automatic replay
occurs after a restart. Recovery files contain no script source or pictures.

## Package installation

The **Session** tab controls pairing, the upload budget and the asset
folder. **Builds** also shows running and recent installations. Expand a package
for its target, object ID and operation counts. **Activity** lists tool
calls. Closing the panel lets the current build continue.

| Tool | What to send |
| --- | --- |
| `aurora_folders` | Optional `query` and `offset`. Lists loaded writable destinations in pages of 50. |
| `aurora_organize` | An array of up to 128 inventory `items` and a `folder`. An empty array finds or creates just the folder. The count excludes items already in the destination. |
| `aurora_remove_script` | The prim `object`, task `item` and exact `name` from `aurora_contents`. Removes that script and checks its absence. This can permanently delete the only copy. |
| `aurora_verify` | An array of `targets`. Each has a distinct world root `object` and optional expected `position`, `rotation` and `scale`. The result includes observed transforms, individual land impacts and the sum. |
| `aurora_install` | A `plan` with a name and 1 to 64 packages. Returns a `job` UUID immediately. |
| `aurora_report` | Omit arguments to list recent jobs. Pass `job` for details. Poll until `report.status` is `complete`, `failed` or `cancelled`. A successful report lookup can describe a failed job. |
| `aurora_cancel` | The initiating client can pass `job` to stop further steps. The viewer user can always stop the build from its report. |

### Shared files and saved plans

`aurora_dependencies` reads up to 2,000 entries in one approved directory
through the viewer. Use `directory` and an optional filename `prefix`.
It groups named LODs, physics meshes, maps, material candidates and scripts.
Review the suggestions. A glTF file could be geometry or a material. The
tool cannot infer face indices or script behaviour from filenames.

An install plan may declare up to 128 named texture and material uploads.
Each key is uploaded once per run and can be used by several faces or
packages. Existing inventory items still use `item`. Script entries can
use a relative `path` or inline `source`. The same upload cap applies to
meshes and shared assets. Resolved keys are recorded in package reports.
For example, pass this as the inner `plan` after checking the face index.

```json
{
  "name": "Crawler",
  "max_cost": 0,
  "assets": [{"key": "paint", "spec": {"kind": "material", "path": "RC40/Paint.gltf"}}],
  "packages": [{
    "name": "Cab", "mesh": {"kind": "mesh", "path": "RC40/Cab_HIGH.dae"},
    "position": {"forward_m": 3},
    "faces": [{"face": 0, "kind": "material", "asset": "paint"}],
    "scripts": [{"name": "Rig", "path": "RC40/Rig.lsl"}]
  }]
}
```

`aurora_save_manifest` accepts a plan with file-backed scripts and returns
a new ID. `aurora_manifests` lists plans for this avatar, or reads one by
`id`. `aurora_run_manifest` previews by default. Check the current files,
object IDs and any cleanup actions before sending `dry_run:false`. Files
are read at installation time. Replay can incur new charges. The lower
of the saved cap and replay `max_cost` applies, subject to the session
budget. Omitted limits default to zero. Poll the returned job as usual.

### Installation example

Example arguments for `aurora_install` using a mesh file and a previously
uploaded inventory object. Replace the example UUIDs and positions before
running it. Quote unfamiliar uploads first.

```json
{
  "plan": {
    "name": "Showroom",
    "max_cost": 80,
    "folder": {"name": "Showroom assets"},
    "packages": [
      {
        "name": "Entrance",
        "mesh": {"kind": "mesh", "path": "Entrance_HIGH.dae", "physics": "Entrance_PHYSICS.dae"},
        "position": [120, 110, 25],
        "rotation": [0, 0, 0, 1],
        "faces": [{"face": 0, "kind": "material", "item": "9169813c-9656-46ce-9c61-92fc7d074848"}],
        "scripts": [{"name": "Initialise", "source": "default { state_entry() { llSetText(\"Welcome\", <1,1,1>, 1.0); } }", "setup_ms": 3000}]
      },
      {
        "name": "Desk",
        "item": "5b848b51-ab74-408f-b852-1a31027e3a1a",
        "position": [122, 114, 25]
      }
    ]
  }
}
```

Each package specifies one source. Use `mesh` for a mesh upload spec,
`item` for a copyable object in inventory or `object` for an existing
editable world root. Every package needs a position in region metres.
Rotation uses x, y, z, w. Scale sets the root prim's dimensions in metres.
The upload cap applies across the whole plan and defaults to zero.
The session limit also applies. Pre-upload materials and textures with
`aurora_upload` and use their inventory IDs in `faces`. Faces and scripts
target the root. Use the individual tools for child prims.

Scripts remain installed unless you give a `setup_ms` delay of 500 to
60000 milliseconds. That requests cleanup of the exact new task item
after the delay and placement check. The delay starts after the running
status is confirmed. It cannot prove the script finished its own work.
For scripts with uncertain timing, leave them installed and verify their
effects before calling `aurora_remove_script`. To remove an existing setup
script, supply `remove` entries with both `item` and `name` on the package.

Use a folder of `{"id":"folder UUID"}` or `{"name":"Assets"}` with an
optional `parent` UUID. The second form finds or creates a child under
that parent, defaulting to the inventory root. A destination moves the
source items, uploads and additional inventory UUIDs specified in each
package's `sort` list. Omit the folder to leave inventory where it is.

For precise placement, pass `"rez_path":"vertical"` to `aurora_rez` or
inside the `plan` of `aurora_install`. The ray starts two metres above
the requested point and ends at it, independent of the camera. The default
`camera` path keeps the existing ray from the viewer. The simulator may
move the initial placement. Check the candidate before editing it.
An install confirms the item's identity, then sets the exact transform.

Pass `"tolerance_mm":5` to `aurora_verify` or inside the install `plan`
for a 5 mm check. The allowed range is 1 to 50 whole millimetres. The
same limit applies before cleanup and at the final check. Read each
root's `position_error_mm` for its 3D distance from the request. This
field is null when there was no expected position.

The installer requires the rezzed object's properties to match the inventory
item and owner. A grid that omits that identity can leave a rezzed object
requiring manual inspection. By default position must match within 5 cm, rotation
within about 1 degree and root size within 1 cm per axis. The final check
requests fresh object updates on the live grid, compares observed poses
and requests fresh land impact. Texture submissions and script side effects require separate
visual checks. Never retry a partial build without inspecting its report.
Cancellation stops future actions. It cannot undo charges, restore scripts
or recall operations already sent.

One JSON report per installation or finished interactive build is written under the viewer account's
`mcp/<inventory root UUID>` folder. The UI loads the 30 most recent
reports. Older files remain on disk. The offline demo uses `mcp-demo`.
Reports may contain object names, locations, UUIDs and compiler diagnostics.
The UI marks a report as session-only if saving failed.

## Offline checks

Run `python -B scripts/test_aurora_mcp.py -v` for the companion with a
simulated viewer. Run `cargo test --workspace --locked mcp` for native
checks. To exercise the viewer without a grid use a separate PowerShell
session from the checkout root.

```powershell
$env:AURORA_DEMO = '1'
cargo run -p aurora-viewer -- --title "Test in-viewer-mcp"
```

Pair, confirm that status reports demo mode, try a screenshot, and select
an editable object. Verify that edits to its root or children return
`user_editing_linkset`. Deselect it and insert a script with the text
`AURORA_DEMO_SYNTAX_ERROR` to simulate a compiler diagnostic. Correct it
using the returned task item. The demo simulates the compile response.
Real compilation, fees and simulator permissions require in-world validation.

For an automated offline run, also set `AURORA_DEMO_MCP=install` and
`AURORA_DEMO_MEDIA_PACK=declined` in the demo environment. The viewer
installs three synthetic packages and opens their report. The scenario
never starts a listening socket. Use `AURORA_DEMO_MCP=panel` for the
initial Session tab. Use `AURORA_DEMO_MCP=build` for an interactive report
with a progress update, a world screenshot, script edits and verification.
Use `AURORA_DEMO_MCP=creator` to add prim renaming, permissions,
inventory insertion, notecard creation, replacement and readback, a
copy to inventory and an eight-frame timed burst.
