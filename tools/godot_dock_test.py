"""Run the real editor plugin against a temporary Stacksave project."""
import os, shutil, subprocess, tempfile
from pathlib import Path

repo = Path(__file__).resolve().parents[1]
vcs = repo/'target/release/vcs'
godot = Path(os.environ.get('GODOT', repo/'target/Godot.app/Contents/MacOS/Godot')).resolve()
with tempfile.TemporaryDirectory() as path:
    root = Path(path)
    def cli(*args):
        subprocess.run([vcs,'-C',root,*args], check=True)
    shutil.copytree(repo/'plugins/godot/addons',root/'addons')
    (root/'project.godot').write_text('''config_version=5
[application]
config/name="Stacksave editor regression"
[editor_plugins]
enabled=PackedStringArray("res://addons/stacksave/plugin.cfg")
''')
    plugin = root/'addons/stacksave/plugin.gd'
    source=plugin.read_text()
    if os.getenv("STACK_FAIL_FIRST_SCAN"):
        source=source.replace('var out := []', """if args[0] == "pending" and startup_scan:
		print("SIMULATED STARTUP SCAN FAILURE")
		finish.call_deferred(args, 1, "file changed during scan")
		return
	var out := []""",1)
    plugin.write_text(source.replace('add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)', '''add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)
\texercise.call_deferred()''') + r'''
func settle() -> void:
	while busy:
		await get_tree().process_frame

func exercise() -> void:
	await settle()
	assert(tree.get_root() != null, message.text)
	run(["layers"])
	await settle()
	assert(detail.get_child_count()==1)
	dialog.hide()
	await get_tree().process_frame
	for verb in ["submit","land"]:
		run(["publish_preview",verb])
		await settle()
		assert("player.gd" in detail.get_child(0).text)
		dialog.hide()
		await get_tree().process_frame
	name_box.text = "First"
	create_group()
	await settle()
	name_box.text = "Second"
	create_group()
	await settle()
	target.select(0)
	run(["hunks","player.gd"])
	await settle()
	assert(detail.get_child_count() == 2)
	detail.get_child(0).button_pressed = true
	dialog.confirmed.emit()
	dialog.hide()
	await settle()
	var first := tree.get_root().get_child(0)
	assert(first.get_child_count()==1)
	tree.transfer.emit(first.get_child(0).get_metadata(0),tree.get_root().get_child(1).get_metadata(0))
	await settle()
	assert(tree.get_root().get_child(1).get_child_count()==1)
	run(["shelve","Second"])
	await settle()
	assert(FileAccess.get_file_as_string("res://player.gd")=="# old\n# same\n# new\n")
	run(["unshelve","Second"])
	await settle()
	assert(FileAccess.get_file_as_string("res://player.gd")=="# new\n# same\n# new\n")
	for file in ["test.png","test.wav"]:
		run(["compare",file])
		await settle()
		assert(detail.get_child(0).get_child_count()>=5)
		dialog.hide()
		await get_tree().process_frame
	for file in ["paint.tres","motion.tres"]:
		run(["compare",file])
		await settle()
		var view = detail.get_child(0)
		assert(view.meshes.size()==2)
		if file=="paint.tres":
			assert(view.meshes[0].material_override.albedo_color!=view.meshes[1].material_override.albedo_color)
		else:
			view.sample(0.5)
			assert(is_equal_approx(view.meshes[0].position.x,0.1))
			assert(is_equal_approx(view.meshes[1].position.x,0.3))
			view.tracks.select(1)
			view.sample(0.5)
			assert(is_equal_approx(view.meshes[1].position.x,0.5))
		dialog.hide()
		await get_tree().process_frame
	for file in ["movement.gd","camera.gd","private.gd"]:
		var code := FileAccess.open("res://"+file, FileAccess.WRITE)
		code.store_string("extends Node\nconst SPEED = 4\n")
		code.close()
	refresh()
	await settle()
	loose_files["movement.gd"].set_checked(0,true)
	loose_files["camera.gd"].set_checked(0,true)
	preview_layer()
	await settle()
	assert(dialog.visible and dialog.get_ok_button().disabled, message.text)
	var preview: String = detail.get_child(1).text
	assert("movement.gd" in preview and "camera.gd" in preview and not "private.gd" in preview, preview)
	detail.get_child(0).text = "Tune movement"
	detail.get_child(0).text_changed.emit("Tune movement")
	assert(not dialog.get_ok_button().disabled)
	var edit := FileAccess.open("res://movement.gd",FileAccess.WRITE)
	edit.store_string("extends Node\nconst SPEED = 9\n")
	edit.close()
	dialog.confirmed.emit()
	dialog.hide()
	await settle()
	assert("preview the layer again" in message.text, message.text)
	preview_layer()
	await settle()
	assert(detail.get_child(0).text == "Tune movement")
	assert("SPEED = 9" in detail.get_child(1).text)
	dialog.confirmed.emit()
	dialog.hide()
	await settle()
	assert("Recorded Tune movement" in message.text, message.text)
	assert(loose_files.has("private.gd") and not loose_files.has("movement.gd"))
	run(["layers"])
	await settle()
	assert(detail.get_child_count()==2)
	assert("Tune movement" in detail.get_child(1).get_child(0).text)
	print("RECORD LAYER VERIFIED")
	print("DOCK VERIFIED")
	get_tree().quit()

''')
    def assets(color, x, line):
        import struct, wave, zlib
        def chunk(name,data):
            return struct.pack(">I",len(data))+name+data+struct.pack(">I",zlib.crc32(name+data))
        (root/'test.png').write_bytes(bytes.fromhex('89504e470d0a1a0a')+chunk(b'IHDR',struct.pack('>IIBBBBB',1,1,8,2,0,0,0))+chunk(b'IDAT',zlib.compress(bytes([0,255*color,0,0])))+chunk(b'IEND',b''))
        with wave.open(str(root/'test.wav'),'wb') as wav:
            wav.setparams((1,2,44100,0,'NONE',''))
            wav.writeframes(bytes([color,0])*4410)
        (root/'player.gd').write_text(f'# {line}\n# same\n# {line}\n')
        (root/'paint.tres').write_text(f'''[gd_resource type="StandardMaterial3D" format=3]
[resource]
albedo_color = Color({color}, 0, 0, 1)
''')
        (root/'motion.tres').write_text(f'''[gd_resource type="Animation" format=3]
[resource]
length = 1.0
tracks/0/type = "position_3d"
tracks/0/path = NodePath("Body")
tracks/0/keys = PackedFloat32Array(0, 1, 0, 0, 0, 1, 1, {x}, 0, 0)
tracks/1/type = "value"
tracks/1/path = NodePath("Sprite:position")
tracks/1/keys = {{"times":PackedFloat32Array(0,1),"transitions":PackedFloat32Array(1,1),"update":0,"values":[Vector2(0,0),Vector2(100,0)]}}
''')
    cli('init')
    assets(0,0.2,'old')
    cli('snapshot')
    assets(1,0.6,'new')
    result=subprocess.run([godot,'--headless','--editor','--path',root,'--quit-after','1500'],
        env=dict(os.environ,STACKSAVE_BIN=str(vcs)),stdout=subprocess.PIPE,stderr=subprocess.STDOUT,
        text=True,timeout=60)
    print(result.stdout)
    if os.getenv('STACK_FAIL_FIRST_SCAN'):assert result.stdout.count('SIMULATED STARTUP SCAN FAILURE')==1
    assert result.returncode==0 and 'DOCK VERIFIED' in result.stdout and 'ERROR:' not in result.stdout
