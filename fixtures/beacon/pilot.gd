extends Node2D

const SKY = preload("res://art/nebula.png")
var ship := Vector2(576, 324)
var beacons := PackedVector2Array()
var time_left := 45.0
var heading := 0.0
var rng := RandomNumberGenerator.new()

func _ready():
    rng.seed = 2718
    for i in 12:
        beacons.append(Vector2(rng.randf_range(55, 1097), rng.randf_range(90, 598)))

func _process(delta):
    if Input.is_action_just_pressed("ui_accept"):
        get_tree().reload_current_scene()
        return
    if time_left <= 0.0 or beacons.is_empty():
        return
    time_left = maxf(0.0, time_left - delta)
    var axis := Input.get_vector("ui_left", "ui_right", "ui_up", "ui_down")
    if axis.length() > 0:
        heading = axis.angle()
    ship = (ship + axis * delta * 310).clamp(Vector2(16, 65), Vector2(1136, 632))
    for i in range(beacons.size() - 1, -1, -1):
        if ship.distance_to(beacons[i]) < 24:
            beacons.remove_at(i)
    queue_redraw()

func _draw():
    draw_texture_rect(SKY, Rect2(0, 0, 1152, 648), false)
    for beacon in beacons:
        draw_circle(beacon, 18 + sin(time_left * 4) * 4, Color("ffbb4433"))
        draw_circle(beacon, 6, Color("ffdd88"))
    draw_set_transform(ship, heading)
    draw_colored_polygon(PackedVector2Array([Vector2(18, 0), Vector2(-12, -10), Vector2(-7, 0), Vector2(-12, 10)]), Color("79fff5"))
    draw_set_transform(Vector2.ZERO)
    var label := "BEACON DRIFT     %02d / 12     %02ds      Arrow keys to fly" % [12 - beacons.size(), ceil(time_left)]
    if time_left == 0 or beacons.is_empty():
        label = ("All beacons recovered!" if beacons.is_empty() else "Time expired") + "     Enter to restart"
    draw_string(ThemeDB.fallback_font, Vector2(32, 42), label, HORIZONTAL_ALIGNMENT_LEFT, -1, 23)

func _exit_tree():
    $Ambience.stop()
