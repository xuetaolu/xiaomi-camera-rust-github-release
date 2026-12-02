-- Per-pane zoom and drag-to-pan controls for embedded mpv windows.

local MIN_ZOOM = 0.0
local MAX_ZOOM = 3.0
local ZOOM_STEP = 0.15

local function clamp(value, low, high)
    return math.max(low, math.min(value, high))
end

local function mouse_position()
    local position = mp.get_property_native("mouse-pos")
    if not position or position.x == nil or position.y == nil then
        return nil
    end
    if position.hover == false then
        return nil
    end
    return { x = position.x, y = position.y }
end

local function zoom_by(direction, scale)
    local current = mp.get_property_number("video-zoom", 0.0)
    local amount = ZOOM_STEP * (scale or 1.0)
    mp.set_property_number("video-zoom", clamp(current + direction * amount, MIN_ZOOM, MAX_ZOOM))
end

local function wheel_binding(direction)
    return function(event)
        -- High-resolution wheels can produce fractional steps; ordinary wheels
        -- report one press with a scale of 1.
        if type(event) ~= "table" then
            zoom_by(direction, 1.0)
            return
        end
        if event.event == "press" or event.event == "down" or event.event == "repeat" then
            zoom_by(direction, event.scale)
        end
    end
end

mp.add_forced_key_binding("WHEEL_UP", "camera-zoom-in", wheel_binding(1), {
    complex = true,
    scalable = true,
})
mp.add_forced_key_binding("WHEEL_DOWN", "camera-zoom-out", wheel_binding(-1), {
    complex = true,
    scalable = true,
})

local drag_origin = nil

local function begin_or_end_drag(event)
    if event.canceled or event.event == "up" then
        drag_origin = nil
        return
    end
    if event.event ~= "down" and event.event ~= "press" then
        return
    end

    local dimensions = mp.get_property_native("osd-dimensions")
    local position = mouse_position()
    if not dimensions or not position then
        drag_origin = nil
        return
    end

    drag_origin = {
        x = position.x,
        y = position.y,
        align_x = mp.get_property_number("video-align-x", 0.0),
        align_y = mp.get_property_number("video-align-y", 0.0),
        horizontal_span = (dimensions.ml or 0) + (dimensions.mr or 0),
        vertical_span = (dimensions.mt or 0) + (dimensions.mb or 0),
    }
end

local function update_drag()
    if not drag_origin then
        return
    end
    local position = mouse_position()
    if not position then
        return
    end

    if math.abs(drag_origin.horizontal_span) > 1.0 then
        local align_x = drag_origin.align_x
            + 2.0 * (position.x - drag_origin.x) / drag_origin.horizontal_span
        mp.set_property_number("video-align-x", clamp(align_x, -1.0, 1.0))
    end
    if math.abs(drag_origin.vertical_span) > 1.0 then
        local align_y = drag_origin.align_y
            + 2.0 * (position.y - drag_origin.y) / drag_origin.vertical_span
        mp.set_property_number("video-align-y", clamp(align_y, -1.0, 1.0))
    end
end

-- Keep the move binding installed and gate it with drag_origin. Dynamically
-- adding/removing it on button events can miss the first move on embedded HWNDs.
mp.add_forced_key_binding("MOUSE_MOVE", "camera-pan-mouse-move", update_drag)
mp.add_forced_key_binding("MBTN_LEFT", "camera-pan", begin_or_end_drag, {
    complex = true,
})

mp.add_forced_key_binding("MOUSE_LEAVE", "camera-pan-leave", function()
    drag_origin = nil
end)
