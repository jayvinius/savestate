"""Exercise the actual dock against a running TLS group in cluster_test."""
from pathlib import Path
import os, shutil, subprocess

def approve_first(path, cert, key, revise):
    repo=Path(__file__).resolve().parents[1]
    shutil.copytree(repo/'plugins/godot/addons',path/'addons')
    (path/'project.godot').write_text('''config_version=5
[application]
config/name="Stacksave team review"
[editor_plugins]
enabled=PackedStringArray("res://addons/stacksave/plugin.cfg")
''')
    plugin=path/'addons/stacksave/plugin.gd'
    plugin.write_text(plugin.read_text().replace('add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)',
        'add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)\n\ttest_review.call_deferred()')+r'''
func settle_review() -> void:
	while busy:
		await get_tree().process_frame

func test_review() -> void:
	await settle_review()
	run(["inbox","--json"])
	await settle_review()
	assert(detail.get_child_count() == 1, message.text)
	detail.get_child(0).pressed.emit()
	await settle_review()
	assert(detail.get_child_count() == 5, message.text)
	if OS.has_environment("STACK_TEST_RETURN"):
		var menu = detail.get_child(0).get_child(0)
		var view = detail.get_child(1)
		assert(menu.selected == 0 and "ship.psd" in view.text and "SPEED = 21" in view.text)
		assert(menu.item_count == 4 and menu.get_item_text(3) == "Since my previous review")
		var shortcut = detail.get_child(0).get_child(1)
		assert(shortcut.text == "Since last review")
		shortcut.pressed.emit()
		assert(menu.selected == 3 and shortcut.text == "Combined diff")
		assert("-const SPEED = 20" in view.text and "+const SPEED = 21" in view.text, view.text)
		assert(not "ship.psd" in view.text)
		assert(not detail.get_child(3).button_pressed and not detail.get_child(4).button_pressed)
		shortcut.pressed.emit()
		assert(menu.selected == 0 and "ship.psd" in view.text)
		print("GODOT INTERDIFF VERIFIED")
		get_tree().quit()
		return
	var selector = detail.get_child(0).get_child(0)
	var patch = detail.get_child(1)
	assert(selector.item_count == 3 and selector.selected == 0)
	assert("SPEED = 20" in patch.text)
	detail.get_child(0).get_child(1).pressed.emit()
	assert(selector.selected == 1)
	assert("ship.psd" in patch.text and not "SPEED = 20" in patch.text)
	detail.get_child(0).get_child(1).pressed.emit()
	assert(selector.selected == 2)
	assert("SPEED = 20" in patch.text and not "ship.psd" in patch.text)
	detail.get_child(2).button_pressed = true
	assert(detail.get_child(3).button_pressed and detail.get_child(4).button_pressed)
	detail.get_child(4).button_pressed = false
	assert(not detail.get_child(2).button_pressed)
	dialog.confirmed.emit()
	dialog.hide()
	await settle_review()
	assert("Approved 1" in message.text, message.text)
	await get_tree().process_frame
	run(["inbox","--json"])
	await settle_review()
	detail.get_child(0).pressed.emit()
	await settle_review()
	selector = detail.get_child(0).get_child(0)
	assert(selector.selected == 0)
	assert("Approved" in selector.get_item_text(1))
	assert("Needs review" in selector.get_item_text(2))
	assert("SPEED = 20" in detail.get_child(1).text and "ship.psd" in detail.get_child(1).text)
	detail.get_child(0).get_child(1).pressed.emit()
	assert(selector.selected == 2)
	assert("SPEED = 20" in detail.get_child(1).text and not "ship.psd" in detail.get_child(1).text)
	assert(not detail.get_child(3).button_pressed and not detail.get_child(4).button_pressed)
	print("GODOT STACK APPROVED")
	get_tree().quit()
''')
    env=dict(os.environ,STACKSAVE_BIN=str(repo/'target/release/vcs'),STACK_USER='artist',STACK_CA=str(cert),STACK_KEY=str(key))
    result=subprocess.run([env['GODOT'],'--headless','--editor','--path',path,'--quit-after','1400'],
        text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env,timeout=70)
    assert result.returncode==0 and 'GODOT STACK APPROVED' in result.stdout and 'ERROR:' not in result.stdout,result.stdout[-2500:]
    revise()
    env['STACK_TEST_RETURN']='1'
    result=subprocess.run([env['GODOT'],'--headless','--editor','--path',path,'--quit-after','1400'],
        text=True,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,env=env,timeout=70)
    assert result.returncode==0 and 'GODOT INTERDIFF VERIFIED' in result.stdout and 'ERROR:' not in result.stdout,result.stdout[-2500:]
    print('Live Godot stack review, selective approval and previous review diff verified',flush=True)
