@tool
extends VBoxContainer

var clips: Array[Animation] = []
var meshes: Array[MeshInstance3D] = []
var tracks: OptionButton
var paths := []
var clock: HSlider
var playing := false

func note(text: String) -> void:
	var label := Label.new()
	label.text = text
	add_child(label)

func setup(ext: String) -> void:
	if ext in ["png","jpg","jpeg","webp"]:
		images(ext)
		return
	if ext == "wav":
		audio_pair()
		return
	tracks = OptionButton.new()
	clock = HSlider.new()
	tracks.hide()
	clock.hide()
	var sides := HBoxContainer.new()
	add_child(sides)
	add_child(tracks)
	add_child(clock)
	for label in ["before","after"]:
		var asset := ResourceLoader.load("res://.vcs/"+label+"."+ext,"",ResourceLoader.CACHE_MODE_IGNORE)
		if not (asset is Material or asset is Animation):
			note("Choose a standalone Material or Animation resource.")
			return
		var col := VBoxContainer.new()
		sides.add_child(col)
		var title := Label.new()
		title.text = label.capitalize()
		col.add_child(title)
		var container := SubViewportContainer.new()
		col.add_child(container)
		var viewport := SubViewport.new()
		viewport.size = Vector2i(300,270)
		viewport.own_world_3d = true
		container.add_child(viewport)
		var camera := Camera3D.new()
		viewport.add_child(camera)
		camera.position = Vector3(0,0,2)
		camera.current = true
		var light := DirectionalLight3D.new()
		light.rotation_degrees = Vector3(-35,-30,0)
		viewport.add_child(light)
		var mesh := MeshInstance3D.new()
		viewport.add_child(mesh)
		meshes.append(mesh)
		if asset is Material:
			mesh.mesh = SphereMesh.new()
			mesh.material_override = asset
		else:
			var box := BoxMesh.new()
			box.size = Vector3(0.65,0.4,0.3)
			mesh.mesh = box
			clips.append(asset)
			title.text += " · %.2fs" % asset.length
			for i in asset.get_track_count():
				var prop := str(asset.track_get_path(i)).get_slice(":",1) if asset.track_get_path(i).get_subname_count() else ""
				var is_2d: bool = asset.track_get_type(i) == Animation.TYPE_VALUE and prop in ["position","scale","rotation"]
				if is_2d or asset.track_get_type(i) in [Animation.TYPE_POSITION_3D,Animation.TYPE_ROTATION_3D,Animation.TYPE_SCALE_3D]:
					var path := str(asset.track_get_path(i))
					if not paths.has(path):
						paths.append(path)
						tracks.add_item(path)
	if clips.is_empty():
		return
	if clips.size()!=2 or tracks.item_count == 0:
		note("Both versions need an Animation. Select 2D or 3D transform tracks.")
		return
	note("Reference box · 2D positions use 100 pixels per unit · shared time")
	tracks.show()
	var play := Button.new()
	play.text = "Play / Pause"
	play.pressed.connect(func(): playing = not playing)
	add_child(play)
	clock.max_value = maxf(clips[0].length,clips[1].length)
	clock.step = 0.001
	clock.show()
	clock.value_changed.connect(sample)
	tracks.item_selected.connect(func(_i): sample(clock.value))
	sample(0)
	playing = true

func _process(delta: float) -> void:
	if playing:
		clock.value = fposmod(clock.value+delta,clock.max_value)

func sample(time: float) -> void:
	for i in clips.size():
		var clip := clips[i]
		var mesh := meshes[i]
		mesh.transform = Transform3D.IDENTITY
		for j in clip.get_track_count():
			if str(clip.track_get_path(j)) != tracks.get_item_text(tracks.selected) or not clip.track_is_enabled(j) or not clip.track_get_key_count(j):
				continue
			var t := minf(time,clip.length)
			match clip.track_get_type(j):
				Animation.TYPE_VALUE:
					var v: Variant = clip.value_track_interpolate(j,t)
					var property := str(clip.track_get_path(j)).get_slice(":",1)
					if property=="position" and v is Vector2:
						mesh.position = Vector3(v.x,-v.y,0)/100
					elif property=="rotation" and v is float:
						mesh.rotation.z = -v
					elif property=="scale" and v is Vector2:
						mesh.scale = Vector3(v.x,v.y,1)
				Animation.TYPE_POSITION_3D: mesh.position = clip.position_track_interpolate(j,t)
				Animation.TYPE_ROTATION_3D: mesh.quaternion = clip.rotation_track_interpolate(j,t)
				Animation.TYPE_SCALE_3D: mesh.scale = clip.scale_track_interpolate(j,t)

func images(ext: String) -> void:
	var frame := Control.new()
	frame.custom_minimum_size = Vector2(600,310)
	add_child(frame)
	var mask := Control.new()
	mask.clip_contents = true
	for side in ["after","before"]:
		var image := Image.load_from_file("res://.vcs/"+side+"."+ext)
		if image == null:
			note("Unable to decode image")
			return
		var rect := TextureRect.new()
		rect.texture = ImageTexture.create_from_image(image)
		rect.expand_mode = TextureRect.EXPAND_IGNORE_SIZE
		rect.stretch_mode = TextureRect.STRETCH_KEEP_ASPECT_CENTERED
		rect.size = frame.custom_minimum_size
		if side == "before":
			frame.add_child(mask)
			mask.size = Vector2(300,310)
			mask.add_child(rect)
		else:
			frame.add_child(rect)
		note("%s · %d × %d" % [side.capitalize(),image.get_width(),image.get_height()])
	var wipe := HSlider.new()
	wipe.max_value = 600
	wipe.value = 300
	wipe.value_changed.connect(func(x): mask.size.x = x)
	add_child(wipe)
	note("Before on the left · After on the right")

func audio_pair() -> void:
	var players: Array[AudioStreamPlayer] = []
	var mix := HSlider.new()
	mix.max_value = 1
	mix.step = 0.01
	for side in ["before","after"]:
		var player := AudioStreamPlayer.new()
		add_child(player)
		player.stream = AudioStreamWAV.load_from_file("res://.vcs/"+side+".wav")
		if not player.stream:
			note("Unable to decode WAV")
			return
		note("%s · %.2fs" % [side.capitalize(),player.stream.get_length()])
		players.append(player)
	players[1].volume_db = -80
	var start := Button.new()
	start.text = "Play both from start"
	start.pressed.connect(func():
		for player in players:
			player.play()
	)
	add_child(start)
	note("Crossfade · Before to After")
	mix.value_changed.connect(func(x):
		players[0].volume_db = linear_to_db(maxf(0.0001,1-x))
		players[1].volume_db = linear_to_db(maxf(0.0001,x))
	)
	add_child(mix)
	var stop := Button.new()
	stop.text = "Stop"
	stop.pressed.connect(func():
		for player in players:
			player.stop()
	)
	add_child(stop)
