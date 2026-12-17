extends SceneTree
func _initialize():
    run.call_deferred()

func run():
    var world = load("res://main.tscn").instantiate()
    root.add_child(world)
    await process_frame
    assert(world.beacons.size() == 12)
    world.ship = world.beacons[0]
    world._process(0.1)
    assert(world.beacons.size() < 12)
    world._process(46.0)
    assert(world.time_left == 0.0)
    world.get_node("Ambience").stop()
    world.queue_free()
    await create_timer(0.25).timeout
    for i in 10:
        await process_frame
    print("Beacon Drift smoke test passed")
    quit()
