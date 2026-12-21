# Bundled OSR

The x64 adapter and its configuration are copied next to `larp.exe` by Cargo and by the standalone packager. Select OSR in the VR page to load it locally. The [source folder](src/README.md) includes the complete renderer, shaders, build script and offline tests.

- ABI `ofxr_osr_v2` adds a camera flag, keeping the 184-byte input and 24-byte receipt. The same DLL exports `ofxr_osr_v1` for callers with no camera flag.
- `RealVR.ini` supplies the renderer's neutral unit conversion. LARP controls the headset IPD and world scale.

The DLL supplies the missing eye color. The unmodified real eye and its raw motion and depth are borrowed from the same AER endpoint used by AFW. OSR receives a clean projection near plane after the eye and pose stamp are decoded. Only OSR sees this projection.

The adapter aligns depth to the full LARP color frame without a crop offset. Pass the original LARP jitter and unjittered adjacent-eye motion. The DLL translates the jitter sign and applies the phase difference only when looking up the earlier raster.

The resolve shader checks camera movement and measured foreground motion after accounting for the changing eye. If the opposite eye sees a closer occluder across both sides of a background edge, the renderer can retain matched history with low relative parallax. It samples the same eye at the fractional camera position when the history offset agrees with that projection.

When a moving character leaves an old silhouette behind, current depth can disprove that foreground even if it appeared camera-locked. The fill pass limits reflection across depth boundaries and can use a nearby exposed patch without making it a reference for other holes.

Only first-person vehicle cameras request cabin motion estimation. This lets OSR follow the dashboard while the car moves and reproject nearby geometry when the driver turns their head. OSR resets its history on transitions into or out of this mode. Other cameras retain the original near-object exemption. AFW is unchanged.

With OSR running, Ctrl+Home records two reconstructions, adjacent real frames and diagnostic buffers locally. The recorder writes an `ofxr-capture-v23286-*` directory beside the executable or in `%LOCALAPPDATA%\ofxr-bridge\Captures`. At 3072×2848 allow approximately 500 MiB per capture. F8 remains the VR recenter command.
