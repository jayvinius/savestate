@tool
extends Tree

signal transfer(source: Dictionary, target: Dictionary)

func _get_drag_data(at: Vector2) -> Variant:
	var item := get_item_at_position(at)
	if not item or not item.get_metadata(0).has("path"):
		return null
	var label := Label.new()
	label.text = item.get_text(0)
	set_drag_preview(label)
	return item.get_metadata(0)

func _can_drop_data(at: Vector2, data: Variant) -> bool:
	var item := get_item_at_position(at)
	return item != null and data is Dictionary and data.get("kind") == "file" and item.get_metadata(0).kind != "shelf"

func _drop_data(at: Vector2, data: Variant) -> void:
	transfer.emit(data, get_item_at_position(at).get_metadata(0))
