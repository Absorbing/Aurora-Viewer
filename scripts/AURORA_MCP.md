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
   asset folder. Leave it empty to disable file imports.
2. Set the maximum L$ for all clients combined. Zero allows quotes and
   operations that cost nothing. Click **Start MCP**.
3. Ask the client to call `aurora_connect`. Compare the eight characters
   in its response with the code in the panel. Approve only a matching
   request you initiated. Each new companion process needs fresh approval.
   Then call `aurora_status`. Check the demo flag, position and budget.
4. Leave the panel open to see calls, or close it and carry on working.
   **Stop and revoke** disconnects all clients and stops further steps.
   An operation already sent to the simulator can complete and incur fees.
   Logging out ends the session. Changing region interrupts the current job.

A paired process can modify your existing editable world objects and run
code in them. The upload budget only covers uploads made through these
tools. It does not limit what scripts do once running. Pair only trusted
clients. Scripts may continue after disconnect. Review prompts from
Second Life yourself. Keep the chosen folder free of private files.
Only local loopback connections are supported. Do not forward this port.

## Creator workflow

| Tool | Request and response |
| --- | --- |
| `aurora_inventory` | Search the loaded inventory by optional `query` and `kind`. Use `object` for a rezzable mesh object. Pages contain up to 50 items. Increment `offset` by 50. |
| `aurora_nearby` | List modifiable root objects and your editable attachments in the current region with `radius` in metres and optional `offset`. Names may be unknown until the viewer has the object's properties. |
| `aurora_inspect` | Pass an `object` UUID for linkset membership, transform, face count and edit lock. The space is region, attachment or HUD. Worn positions and rotations use the viewers attachment editing coordinates. A mesh face count may still be loading. |
| `aurora_quote` | Pass a `spec` as below. For meshes the response includes land impact and weights when the simulator supplies them. |
| `aurora_upload` | Pass the same `spec` plus `max_cost` in L$. The price is checked again. Use the returned inventory `item`. Map uploads may precede a material. |
| `aurora_rez` | Pass a copyable inventory `item` and region `position` in metres. The reply is a candidate from new selected roots. Verify it before editing. Avoid simultaneous manual rezzing. |
| `aurora_apply` | Pass `object`, zero-based `face`, inventory `item` and `kind` of `texture` or `material`. Items requiring a manual rights transfer must be handled in the viewer. |
| `aurora_transform` | Pass `object` and any of `position`, `scale` (metres) and `rotation` (quaternion in x, y, z, w order). |
| `aurora_link` | Pass distinct root UUIDs as `objects`. The first is the desired root. Wait for the link to be observed. |
| `aurora_contents` | List up to 50 task inventory items for an `object`, with optional `offset`. |
| `aurora_script` | Pass `object`, a unique `name` and LSL `source`. Creates a stopped task item, compiles for Mono, requests running and checks running status. To correct a compile error, reuse its `item`, object and name. |
| `aurora_script_errors` | Pass `object` for up to 25 recent script debug lines from that prim since MCP started. The viewer only receives these for your own objects. This excludes owner-say and private conversations. |
| `aurora_screenshot` | Pass `eye` and `target` in region coordinates. Optional `width`, `height`, `fov_degrees`. Returns a PNG, normally 1280 by 720. Each dimension must be 64 to 2560, at most 3,686,400 pixels total. Close Second camera and leave mouselook first. Only the loaded world can be drawn. |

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

The viewer processes one job at a time. A busy reply means the request
was refused. The viewer protects a whole linkset while any of its prims
is selected or open in the script editor. A submitted edit can still be
rejected by the grid. Inspect the result or capture another view.
A timeout or lost connection can mean that a write was sent. Check the
world and inventory before retrying. Uncertain fees remain reserved.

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
