# iOS DATA and HD packaging

Both universal iPhone and iPad packages use one native no-JIT host and the same
byte-verified 1.3.34 guest IPA from the Android distribution marker.
DATA includes the original game data. HD adds the marker's 4× PNG set.
The host reads those immutable resources from its app bundle. Saves,
preferences and optional local imports are outside the bundle. Both packages
use the same bundle ID for replacement installs under the same signing identity.
The launcher menu switches between included data and existing local data when
both are present.

Build the universal unsigned device host with the existing Apple workflow.
Run the two local stages from the repository root, using a new output directory:

```powershell
python tools/ios-ci/package_bundled_game.py prepare --marker <vandal.marker> --out <prepared>
python tools/ios-ci/package_bundled_game.py package --host <unsigned-host.ipa> --host-manifest <device-manifest.json> --prepared <prepared> --out <candidates>
```

The local packer rechecks both IPAs and writes SHA-256 receipts. Device
acceptance covers a clean signed install of DATA, an HD replacement under the
same signing identity, actual 4× texture replacement, a return to DATA, and
a readable save throughout. Sign the final wrapped artifact for the intended
device after packaging.
