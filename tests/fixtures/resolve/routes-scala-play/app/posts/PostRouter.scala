package posts

import play.api.routing.Router.Routes
import play.api.routing.SimpleRouter
import play.api.routing.sird._

class PostRouter(controller: PostController) extends SimpleRouter {
  override def routes: Routes = {
    case GET(p"/$id") => controller.show(id)
  }
}
