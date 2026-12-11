# Workflow runner decisions

This fork has no Blacksmith runners. GitHub-hosted runners are also unusable
while the private repository's Actions billing is blocked (jobs fail before
starting). Every workflow below either ran on a `blacksmith-*` label or had a
job that did, so each one has a recorded decision. Workflows that would still
run on a GitHub-hosted runner are disabled in the repository settings until
either buying Blacksmith minutes, fixing Actions billing, or adding a
self-hosted runner. A workflow with a job-level `if:` that is always false never
queues; it is kept as upstream code without a runner change.

| Workflow                            | Decision                                                                                                                                                                                   |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ci.yml`                            | Retargeted to `ubuntu-24.04`; the one remaining macOS Blacksmith job is permanently skipped (`if: ${{ false }}`). Disabled in repository settings while hosted Actions billing is blocked. |
| `deploy-relay.yml`                  | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `desktop-macos-preview-publish.yml` | Disabled: preview publishing needs Blacksmith and Apple signing.                                                                                                                           |
| `desktop-macos-preview.yml`         | Disabled: `preview:mac` build needs Blacksmith.                                                                                                                                            |
| `mobile-android-apk.yml`            | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `mobile-dev-client.yml`             | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `mobile-eas-preview-build.yml`      | Disabled: only called by the disabled Mobile EAS Preview.                                                                                                                                  |
| `mobile-eas-preview-fork.yml`       | Disabled: needs Blacksmith preview signing.                                                                                                                                                |
| `mobile-eas-preview.yml`            | Disabled: needs Blacksmith preview signing.                                                                                                                                                |
| `mobile-eas-production-build.yml`   | Disabled: only called by the disabled Mobile EAS Production.                                                                                                                               |
| `mobile-eas-production.yml`         | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `mobile-fingerprint-check.yml`      | Retargeted to `ubuntu-24.04`; disabled in repository settings while hosted Actions billing is blocked.                                                                                     |
| `mobile-fingerprint-label.yml`      | Disabled with the check it labels; it has no Blacksmith runner.                                                                                                                            |
| `mobile-showcase-screenshots.yml`   | Disabled: manual macOS capture lane needs Blacksmith.                                                                                                                                      |
| `publish-aur.yml`                   | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `relay-preview-cleanup.yml`         | Disabled: relay previews are upstream infrastructure.                                                                                                                                      |
| `relay-preview.yml`                 | Disabled: relay previews are upstream infrastructure.                                                                                                                                      |
| `release-desktop.yml`               | Disabled: called only by the upstream-only Release workflow and the disabled Desktop macOS Preview Publish workflow.                                                                       |
| `release.yml`                       | Disabled: upstream-only (`github.repository == 'pingdotgg/t3code'`).                                                                                                                       |
| `web-preview.yml`                   | Retargeted to `ubuntu-24.04`; disabled in repository settings while hosted Actions billing is blocked.                                                                                     |
| `windows-tests.yml`                 | Retargeted to `windows-latest`; disabled in repository settings until Actions billing works.                                                                                               |
