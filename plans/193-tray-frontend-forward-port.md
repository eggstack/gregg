# 193: Tray frontend forward-port

Status: in progress; not release-qualified.

Forward-port the optional GUI from draft #4 at 70223e3 onto current main without replacing owner Plans 187–191. Historical GUI plan numbers and measurements included in the original GUI evidence refer to that independent branch only.

- [ ] Core owner lock, update-quiesce, endpoint and display semantics retained.
- [ ] Native three-platform GUI build/test and ordinary seven core gates.
- [ ] Actual bounded local-IPC recovery and non-healthy tray while disconnected.
- [ ] Unified close/focus lifecycle and registered Linux tray host detection in the stacked candidate; native gate pending.
- [ ] macOS click-time cursor-screen placement with real visible frame; native compile/interactive acceptance pending. Windows/Wayland corner fallback remains explicit.
- [ ] Full multi-platform interactive desktop placement and menu-bar acceptance.
- [ ] Current footprint and packaging qualification.

No release, publication or deployment is authorized by this plan.
