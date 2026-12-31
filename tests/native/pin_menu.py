"""Named actions for native tests of the grouped pin context menu."""

MENU_WIDTH = 300
MENU_HEIGHT = 379
ACTION_Y = {
    "copy": 16, "save": 48, "flip": 89, "rotate": 121,
    "rotate-counterclockwise": 153, "crop": 185, "reset-view": 217,
    "size": 258, "opacity": 290, "click-through": 331, "close": 363,
}
SUBMENU_Y = {"size-down": 57, "size-up": 89, "reset-size": 121,
             "opacity-down": 57, "opacity-up": 89, "reset-opacity": 121}


def menu_background(pixel):
    return tuple(pixel) in ((31, 33, 34), (250, 250, 251))


def menu_position(x, y, output_width, output_height, output_x=0, output_y=0):
    return (max(output_x, min(x, output_x + output_width - min(MENU_WIDTH, output_width))),
            max(output_y, min(y, output_y + output_height - min(MENU_HEIGHT, output_height))))


def action_y(action, available_height=MENU_HEIGHT):
    if action in SUBMENU_Y:
        return round(SUBMENU_Y[action] * min(137, available_height) / 137)
    return round(ACTION_Y[action] * min(MENU_HEIGHT, available_height) / MENU_HEIGHT)
