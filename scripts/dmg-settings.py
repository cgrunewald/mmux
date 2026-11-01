# dmgbuild settings for scripts/package-dmg.sh. Window 640x420 pt; coordinates are icon centres.
import os.path
app = defines["app"]
files = [app]
symlinks = {"Applications": "/Applications"}
badge_icon = None
icon = defines["icon"]          # volume icon
background = defines["bg"]      # hidpi tiff (1x + 2x)
format = "UDZO"
filesystem = "HFS+"
show_status_bar = show_tab_view = show_toolbar = show_pathbar = show_sidebar = False
window_rect = ((200, 160), (640, 420))
default_view = "icon-view"
show_icon_preview = False
arrange_by = None
icon_size = 128
text_size = 13
icon_locations = {os.path.basename(app): (170, 230), "Applications": (470, 230)}
