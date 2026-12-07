# Windows Defender false positive

The Windows beta is a new unsigned executable. Microsoft Defender's
machine-learning heuristic can classify it as
`Trojan:Win32/Bearfoos.A!ml` even though the file is built from this public
source tree. The `!ml` suffix means a model score, not a virus signature.

## What the app does about it

Since 0.2.1-beta the executable embeds:

- full Windows version metadata: company, product, description, original
  filename, copyright and version;
- an `asInvoker` application manifest with Windows 10/11 compatibility,
  per-monitor DPI and long-path support.

`0.2.1-beta` was scanned with Microsoft Defender and launched from the Desktop
without a detection. `scripts/check-windows-resources.ps1` guards these
resources in CI.

## If Defender still removes a build

1. Open **Windows Security → Virus & threat protection → Protection history**.
2. Open the `Trojan:Win32/Bearfoos.A!ml` entry, choose **Actions → Restore**,
   then **Allow on device**. If the app lives in a dedicated folder, exclude
   that folder instead of the whole Desktop:
   ```powershell
   Add-MpPreference -ExclusionPath "C:\path\to\L4D2ServerBox"
   ```
3. Compare the file with the release SHA-256. Release notes include the hash;
   `scripts` and the release page never rely on a mirror.

## Report it to Microsoft

Only a Microsoft reclassification clears the hash for every user. Submit the
exact file as a software developer:

<https://www.microsoft.com/en-us/wdsi/filesubmission>

- Product: **Microsoft Defender Antivirus (Windows 11)**
- Expected classification: **Incorrectly detected as malware/malicious**
- Detection name: `Trojan:Win32/Bearfoos.A!ml`
- Include the release URL, SHA-256 and a short note that the source is public
  and the binary contains no packed or downloaded payload.

Microsoft whitelists a specific hash, so a future release may need a new
submission.

## Long-term fix

Code signing with a trusted Authenticode certificate is the durable remedy.
Options for an open-source project:

- **SignPath Foundation** — free for eligible OSS projects, publisher shows as
  SignPath Foundation.
- **Azure Trusted Signing** — Microsoft's monthly service; eligibility depends
  on the account's country and business history.
- **OV/EV code-signing certificate** — paid, requires identity verification.

A self-signed certificate does not help: Windows does not trust it and
Defender still sees an anonymous publisher.
