# Miru Multi-Distro E2E Verification Summary

- **Generated (UTC)**: `2026-12-15T03:08:02Z`

| Distro | Status | Target PAM | Checks | Drop-in | Host Intact | Pruned | Post-run `/` Free |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `debian12` | `PASS` | `gdm-password` | `17/17` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `ubuntu2404` | `PASS` | `gdm-password` | `17/17` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `mint22` | `PASS` | `cinnamon-screensaver` | `17/17` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `popos2404` | `PASS` | `cosmic-greeter` | `17/17` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `cachyos` | `PASS` | `sddm` | `17/17` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `fedora_vm` | `PASS` | `authselect (custom/miru)` | `20/20` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
| `nixos` | `PASS` | `security.pam.services.gdm-password (pam_harness --confdir)` | `15/15` | `False` | `True` | `True` | `23G free / 464G total (96% used)` |
