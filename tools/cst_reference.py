# Regenerate src/cst_reference.json:  pip install colour-science  then  python tools/cst_reference.py src/cst_reference.json
# Reference values for the app's colour space transforms, from colour-science (decoded-video convention:
# curves Sony/Panasonic/Fuji/Nikon/Canon define in 10-bit code values are given range-expanded).
import json, math, sys, warnings; warnings.filterwarnings("ignore")
import numpy as np, colour, colour.models as m
F = dict(out_normalised_code_value=False)
curves = {
    "Srgb": m.eotf_inverse_sRGB,
    "Pq": lambda x: m.eotf_inverse_ST2084(x * 100.0),
    "Hlg": m.oetf_BT2100_HLG,
    "AppleLog": m.log_encoding_AppleLogProfile,
    "ArriLogC3": m.log_encoding_ARRILogC3,
    "ArriLogC4": m.log_encoding_ARRILogC4,
    "SLog3": lambda x: m.log_encoding_SLog3(x, **F),
    "VLog": lambda x: m.log_encoding_VLog(x, **F),
    "CanonLog3": lambda x: m.log_encoding_CanonLog3(x, **F),
    "Log3G10": m.log_encoding_Log3G10,
    "FLog": lambda x: m.log_encoding_FLog(x, **F),
    "FLog2": lambda x: m.log_encoding_FLog2(x, **F),
    "NLog": lambda x: m.log_encoding_NLog(x, **F),
    "BmdFilmGen5": m.oetf_BlackmagicFilmGeneration5,
    "DLog": m.log_encoding_DJIDLog,
    "AcesCct": m.log_encoding_ACEScct,
}
xs = [-0.01, 0.0, 0.0005, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.18, 0.35, 0.5, 0.9, 1.0, 2.0, 5.0, 10.0, 30.0]
out = {"curves": {}, "gamuts": {}}
for name, f in curves.items():
    pts = []
    for x in xs:
        if name in ("Pq", "Hlg") and x < 0: continue
        y = float(f(x))
        if math.isfinite(y): pts.append([x, y])
    out["curves"][name] = pts
spaces = {
    "Rec709": "ITU-R BT.709", "Rec2020": "ITU-R BT.2020", "P3D65": "P3-D65", "AcesAp0": "ACES2065-1", "AcesAp1": "ACEScg",
    "ArriWide3": "ARRI Wide Gamut 3", "ArriWide4": "ARRI Wide Gamut 4", "SGamut3": "S-Gamut3", "SGamut3Cine": "S-Gamut3.Cine",
    "VGamut": "V-Gamut", "CinemaGamut": "Cinema Gamut", "RedWide": "REDWideGamutRGB", "BmdWideGen5": "Blackmagic Wide Gamut", "DGamut": "DJI D-Gamut",
}
for k, v in spaces.items():
    out["gamuts"][k] = np.asarray(colour.matrix_RGB_to_RGB(colour.RGB_COLOURSPACES[v], colour.RGB_COLOURSPACES["ITU-R BT.2020"], chromatic_adaptation_transform="Bradford")).flatten().tolist()
json.dump(out, open(sys.argv[1], "w"), indent=1)
print("ok", colour.__version__)
