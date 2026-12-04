"""Finder icon view for the Tenure install disk. Positions are in points."""

format = "UDZO"
files = [defines["app"]]
symlinks = {"Applications": "/Applications"}
background = defines["background"]
icon = defines["app"] + "/Contents/Resources/Tenure.icns"
window_rect = ((150, 160), (720, 480))
icon_locations = {"Tenure.app": (195, 345), "Applications": (525, 345)}
icon_size = 80
text_size = 13
