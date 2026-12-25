package controllers

import play.api.mvc._

class OrderController(cc: ControllerComponents) extends AbstractController(cc) {
  def show(id: Long) = Action { Ok("") }
  def create() = Action { Ok("") }
  def helper() = 1
}
