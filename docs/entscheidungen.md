# Decisions

| Date | Decision | Reason |
|---|---|---|
| 2026-12-24 | UI audits load the unchanged `web/page.html` against the real API of `core/`, served by a throwaway host harness with invented meters (`999999xx`). The harness is not part of the repository. | Audits must not need a board or change product code, and CI produces no screenshots of the page. |
