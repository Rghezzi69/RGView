# Known issue: the GPU renderer can stop drawing during fast mouse-wheel zooming (Windows)

**Status:** open, not reported upstream. Seen only in RGView on Windows with the GPU renderer
(`femtovg-wgpu` on Direct3D 12). OpenGL is RGView's default renderer on Windows, so most users
never meet it. A minimal example that shows it has not been found yet, so it has not been reported
to the Slint project.

## What happens

With a large image (6000×4000) in a maximised window, each mouse-wheel event zooms the image.
With wheel events arriving every 16.7 ms (about 60 per second) for 5 seconds, RGView sometimes
falls into a state where **every wheel event is handled but no frame is drawn** until the wheel
stops:

| Second | Wheel events handled | Frames drawn |
| --- | --- | --- |
| 1 | 42 | 0 |
| 2 | 60 | 0 |
| 3 | 60 | 0 |
| 4 | 58 | 0 |
| 5 | 59 | 0 |

In other runs of the same test it draws 42–50 frames a second throughout. In four runs, each with
two 5-second wheel phases, drawing stopped for a whole phase once, and for the last 1–2 seconds of
a phase twice. Each frame that is drawn takes 1–2 ms between `BeforeRendering` and
`AfterRendering`.

With the OpenGL renderer (`femtovg`), the same image and input give 58–60 fps every time.

**Workaround:** use the OpenGL renderer (the default on Windows; Settings → Renderer).

## Where it was seen

- Slint 1.19.1, winit backend, `renderer-femtovg-wgpu` with `BackendSelector::require_d3d()`
  (Direct3D 12)
- Windows 11 Pro 24H2 (build 26200), Intel integrated graphics, display at 200% scale, 60 Hz

## Probable cause (not confirmed)

`femtovg-wgpu` presents with `PresentMode::AutoVsync`, and on Windows winit's redraw request is
delivered through `WM_PAINT`, which Windows sends only when no other message is waiting
(rust-windowing/winit#4656). Once the event loop falls into step with the input, a wheel message
may always be waiting when the redraw would be delivered.

Possible fixes in Slint or winit:

- a way to choose the present mode, such as `Mailbox`, or `Fifo` with a maximum frame latency of
  1;
- or redrawing from the event loop's `about_to_wait` instead of waiting for `WM_PAINT`.

## Related reports

Searched slint-ui/slint and rust-windowing/winit issues on 2026-11-25. No exact duplicate.

- slint-ui/slint#14969: femtovg-wgpu (DX12) drag-resizing blocks the UI thread on Windows; the
  present mode is fixed to `AutoVsync`. Open. The closest Slint report, but the trigger is
  resizing, not wheel input.
- rust-windowing/winit#4656: on Windows, `RedrawRequested` is delayed while input keeps arriving,
  because `WM_PAINT` is only sent when the message queue is empty. Open. The closest match for
  the mechanism.
- slint-ui/slint#8693 and #9438: why femtovg-wgpu presents with vsync (`AutoVsync`). Closed.

## Attempts at a minimal example

A separate 120-line Slint 1.19.1 app (not in this repository) with the same set-up — maximised
window, 6000×4000 image, zoom on every wheel event, Direct3D 12, and a PowerShell script that
sends the same wheel input — never stalled: 58–60 fps at 60 wheel events a second and 30 fps at
30 a second, in four runs of 10 seconds. These did not trigger it either:

- 5 or 10 ms of extra work per wheel event
- text that changes with every event
- the `accessibility` feature
- a menu bar
- a grab mouse cursor
- `SLINT_DEBUG_PERFORMANCE`
- a background thread calling `invoke_from_event_loop` 60 or 120 times a second during the wheel
  input, standing in for RGView's decode and preload results (58–60 fps, four runs)

RGView's start-up workaround for background results (a chain of 4 ms single-shot timers) stops at
the first frame, so it is not running when the stall happens.

So something else in RGView is part of the cause, and it may turn out to be in RGView rather than
in Slint. It will be reported upstream once a minimal example shows it.
